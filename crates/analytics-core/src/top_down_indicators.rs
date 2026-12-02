//! Coarse-to-fine interpretation of the chart's indicator concept families.
//!
//! Each family keeps its own score and semantics. Higher-timeframe context is
//! anchored once per family; lower frames are checked against that context
//! rather than averaged into a single cross-frame vote.

use crate::hierarchy::Direction;
use crate::indicator_heatmap::{FamilyReading, IndicatorHeatmap};
use crate::types::Timeframe;
use serde::Serialize;
use std::str::FromStr;

/// How one timeframe relates to its family's highest available directional
/// context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FamilyFrameRelation {
    /// The highest available directional reading for this family.
    ContextAnchor,
    /// The reading agrees with the family context.
    Aligns,
    /// The reading conflicts with the family context.
    Conflicts,
    /// The reading is available but has no directional bias.
    Neutral,
    /// The family did not produce a usable directional reading.
    Unavailable,
    /// The family describes risk conditions and is not directional.
    RiskContext,
}

/// Top-down result for one indicator family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TopDownFamilyStatus {
    /// Directional readings align with the highest available context.
    Bullish,
    /// Directional readings align with the highest available context.
    Bearish,
    /// A lower timeframe conflicts with the family context.
    Mixed,
    /// Readings are available but do not establish directional context.
    Neutral,
    /// The family reports risk conditions rather than direction.
    RiskContext,
    /// No usable family reading is available.
    InsufficientData,
}

/// Overall result across the indicator families, without averaging their
/// distinct analytical meanings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TopDownIndicatorStatus {
    /// Directional family contexts agree and no lower-frame conflict exists.
    Directional,
    /// Families disagree with one another or a lower frame conflicts with its
    /// family context.
    Mixed,
    /// Readings are available but do not establish directional context.
    Neutral,
    /// No directional family produced a usable reading.
    InsufficientData,
}

/// One family reading and its relationship to the top-down context.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TopDownFamilyFrame {
    /// Timeframe, in coarse-to-fine order.
    pub timeframe: String,
    /// The original family interpretation.
    pub state: String,
    /// Directional family score, when available. It is not a probability.
    pub score: Option<f64>,
    /// Input-quality estimate from the underlying heatmap.
    pub confidence: f64,
    /// Relation to the highest available directional reading.
    pub relation: FamilyFrameRelation,
}

/// Coarse-to-fine analysis for one concept family.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TopDownFamilyAnalysis {
    /// Stable family identifier, such as `trend` or `volatility`.
    pub id: String,
    /// Human-readable family name.
    pub name: String,
    /// Highest available timeframe that establishes directional context.
    pub context_timeframe: Option<String>,
    /// Directional context for this family, when one exists.
    pub direction: Option<Direction>,
    /// Family-local result, including any lower-timeframe conflict.
    pub status: TopDownFamilyStatus,
    /// Per-timeframe family findings in coarse-to-fine order.
    pub frames: Vec<TopDownFamilyFrame>,
    /// Lower timeframes opposing the context anchor.
    pub conflicting_timeframes: Vec<String>,
}

/// Top-down report for all indicator families in an [`IndicatorHeatmap`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TopDownIndicatorAnalysis {
    /// Cross-family result. No score or probability is fabricated.
    pub status: TopDownIndicatorStatus,
    /// A direction only when the available family anchors do not disagree.
    pub direction: Option<Direction>,
    /// Family reports, each preserving its own calculation and interpretation.
    pub families: Vec<TopDownFamilyAnalysis>,
    /// Human-readable summary of alignment, conflicts, and coverage.
    pub summary: String,
}

/// Compare each heatmap family from the coarsest available timeframe to the
/// finest. Volatility remains risk context and never votes on direction.
#[must_use]
pub fn analyze_top_down_families(heatmap: &IndicatorHeatmap) -> TopDownIndicatorAnalysis {
    let mut frames: Vec<_> = heatmap.frames.iter().collect();
    frames.sort_by(|left, right| {
        timeframe_nanos(&right.timeframe).cmp(&timeframe_nanos(&left.timeframe))
    });

    let mut family_ids = Vec::<String>::new();
    for frame in &frames {
        for family in &frame.families {
            if !family_ids.iter().any(|id| id == &family.id) {
                family_ids.push(family.id.clone());
            }
        }
    }

    let families: Vec<_> = family_ids
        .iter()
        .filter_map(|id| {
            let readings: Vec<(String, Option<&FamilyReading>)> = frames
                .iter()
                .map(|frame| {
                    (
                        frame.timeframe.clone(),
                        frame.families.iter().find(|family| family.id == *id),
                    )
                })
                .collect();
            analyze_family(id, &readings)
        })
        .collect();

    let directional: Vec<_> = families
        .iter()
        .filter_map(|family| family.direction.map(|direction| (&family.id, direction)))
        .collect();
    let has_conflicting_family = families
        .iter()
        .any(|family| family.status == TopDownFamilyStatus::Mixed);
    let directions_disagree = directional
        .first()
        .is_some_and(|(_, first)| directional.iter().any(|(_, direction)| direction != first));
    let direction = if directions_disagree {
        None
    } else {
        directional.first().map(|(_, direction)| *direction)
    };
    let has_neutral_reading = families
        .iter()
        .any(|family| family.status == TopDownFamilyStatus::Neutral);
    let status = if has_conflicting_family || directions_disagree {
        TopDownIndicatorStatus::Mixed
    } else if direction.is_some() {
        TopDownIndicatorStatus::Directional
    } else if has_neutral_reading {
        TopDownIndicatorStatus::Neutral
    } else {
        TopDownIndicatorStatus::InsufficientData
    };

    let conflicting_families: Vec<_> = families
        .iter()
        .filter(|family| family.status == TopDownFamilyStatus::Mixed)
        .map(|family| family.name.as_str())
        .collect();
    let direction_text = match direction {
        Some(Direction::Bullish) => "bullish",
        Some(Direction::Bearish) => "bearish",
        Some(Direction::Neutral) | None => "not established",
    };
    let summary = if conflicting_families.is_empty() && !directions_disagree {
        format!(
            "Indicator-family top-down direction is {direction_text}; {} directional families were available. Volatility remains a risk context, not a directional vote.",
            directional.len()
        )
    } else {
        let conflict_text = if directions_disagree {
            "directional family contexts disagree".to_string()
        } else {
            format!(
                "{} conflict with their own higher-timeframe context",
                conflicting_families.join(", ")
            )
        };
        format!(
            "Indicator families have mixed top-down evidence; {conflict_text}. Direction is {direction_text}. Volatility remains a risk context, not a directional vote."
        )
    };

    TopDownIndicatorAnalysis {
        status,
        direction,
        families,
        summary,
    }
}

fn analyze_family(
    id: &str,
    readings: &[(String, Option<&FamilyReading>)],
) -> Option<TopDownFamilyAnalysis> {
    let first = readings.iter().find_map(|(_, reading)| *reading)?;
    let is_risk_family = id == "volatility";
    let directions: Vec<Option<Direction>> = readings
        .iter()
        .map(|(_, reading)| reading.and_then(|family| family_direction(id, family)))
        .collect();
    let anchor_index = if is_risk_family {
        None
    } else {
        directions.iter().position(Option::is_some)
    };
    let direction = anchor_index.and_then(|index| directions[index]);
    let context_timeframe =
        anchor_index.and_then(|index| readings.get(index).map(|(timeframe, _)| timeframe.clone()));

    let mut conflicting_timeframes = Vec::new();
    let frames = readings
        .iter()
        .enumerate()
        .map(|(index, (timeframe, reading))| {
            let Some(family) = reading else {
                return unavailable_frame(timeframe);
            };
            let relation = if is_risk_family {
                FamilyFrameRelation::RiskContext
            } else if let Some(anchor) = anchor_index {
                if index < anchor {
                    if family.score.is_some() {
                        FamilyFrameRelation::Neutral
                    } else {
                        FamilyFrameRelation::Unavailable
                    }
                } else if index == anchor {
                    FamilyFrameRelation::ContextAnchor
                } else {
                    match directions[index] {
                        Some(current) if Some(current) == direction => FamilyFrameRelation::Aligns,
                        Some(_) => {
                            conflicting_timeframes.push(timeframe.clone());
                            FamilyFrameRelation::Conflicts
                        }
                        None if family.score.is_some() => FamilyFrameRelation::Neutral,
                        None => FamilyFrameRelation::Unavailable,
                    }
                }
            } else if family.score.is_some() {
                FamilyFrameRelation::Neutral
            } else {
                FamilyFrameRelation::Unavailable
            };
            TopDownFamilyFrame {
                timeframe: timeframe.clone(),
                state: family.state.clone(),
                score: family.score,
                confidence: family.confidence,
                relation,
            }
        })
        .collect();

    let status = if is_risk_family {
        TopDownFamilyStatus::RiskContext
    } else if !conflicting_timeframes.is_empty() {
        TopDownFamilyStatus::Mixed
    } else {
        match direction {
            Some(Direction::Bullish) => TopDownFamilyStatus::Bullish,
            Some(Direction::Bearish) => TopDownFamilyStatus::Bearish,
            Some(Direction::Neutral) => TopDownFamilyStatus::Neutral,
            None if readings
                .iter()
                .any(|(_, reading)| reading.is_some_and(|family| family.score.is_some())) =>
            {
                TopDownFamilyStatus::Neutral
            }
            None => TopDownFamilyStatus::InsufficientData,
        }
    };

    Some(TopDownFamilyAnalysis {
        id: id.into(),
        name: first.name.clone(),
        context_timeframe,
        direction,
        status,
        frames,
        conflicting_timeframes,
    })
}

fn unavailable_frame(timeframe: &str) -> TopDownFamilyFrame {
    TopDownFamilyFrame {
        timeframe: timeframe.into(),
        state: "unavailable".into(),
        score: None,
        confidence: 0.0,
        relation: FamilyFrameRelation::Unavailable,
    }
}

fn family_direction(id: &str, family: &FamilyReading) -> Option<Direction> {
    if id == "volatility" {
        return None;
    }
    let score = family.score.filter(|score| score.is_finite())?;
    let threshold = match id {
        "trend" => 22.0,
        "momentum" | "volume" | "statistical" => 20.0,
        _ => 20.0,
    };
    if score >= threshold {
        Some(Direction::Bullish)
    } else if score <= -threshold {
        Some(Direction::Bearish)
    } else {
        None
    }
}

fn timeframe_nanos(value: &str) -> i64 {
    Timeframe::from_str(value).map_or(0, Timeframe::nanos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator_heatmap::{
        FamilyReading, HeatmapConsensus, HeatmapMetric, IndicatorHeatmap,
    };

    fn family(id: &str, _timeframe: &str, score: Option<f64>, state: &str) -> FamilyReading {
        FamilyReading {
            id: id.into(),
            name: id.into(),
            score,
            state: state.into(),
            confidence: 80.0,
            metrics: Vec::<HeatmapMetric>::new(),
            indicators: Vec::new(),
            basis: "test candles".into(),
            note: None,
        }
    }

    fn heatmap(families: Vec<(&str, Vec<FamilyReading>)>) -> IndicatorHeatmap {
        let frames = families
            .into_iter()
            .map(
                |(timeframe, families)| crate::indicator_heatmap::FrameReading {
                    timeframe: timeframe.into(),
                    observed_at_ns: None,
                    bars: 100,
                    families,
                },
            )
            .collect();
        IndicatorHeatmap {
            symbol: "TEST".into(),
            base_timeframe: "5m".into(),
            frames,
            consensus: HeatmapConsensus {
                score: 0.0,
                signal: "mixed / neutral".into(),
                confidence: 0.0,
                alignment_pct: 0.0,
                readings: 0,
                note: String::new(),
            },
        }
    }

    #[test]
    fn family_context_anchors_on_the_coarsest_direction_and_flags_lower_conflict() {
        let result = analyze_top_down_families(&heatmap(vec![
            ("5m", vec![family("trend", "5m", Some(-40.0), "bearish")]),
            ("1h", vec![family("trend", "1h", Some(45.0), "bullish")]),
            ("15m", vec![family("trend", "15m", Some(30.0), "bullish")]),
        ]));
        let trend = result
            .families
            .iter()
            .find(|family| family.id == "trend")
            .unwrap();

        assert_eq!(trend.context_timeframe.as_deref(), Some("1h"));
        assert_eq!(trend.direction, Some(Direction::Bullish));
        assert_eq!(trend.status, TopDownFamilyStatus::Mixed);
        assert_eq!(trend.conflicting_timeframes, vec!["5m"]);
        assert_eq!(
            trend
                .frames
                .iter()
                .map(|frame| frame.timeframe.as_str())
                .collect::<Vec<_>>(),
            vec!["1h", "15m", "5m"]
        );
        assert_eq!(result.status, TopDownIndicatorStatus::Mixed);
    }

    #[test]
    fn volatility_is_risk_context_and_does_not_vote_on_direction() {
        let result = analyze_top_down_families(&heatmap(vec![(
            "1h",
            vec![
                family("trend", "1h", Some(40.0), "bullish"),
                family("volatility", "1h", None, "compression"),
            ],
        )]));
        assert_eq!(result.status, TopDownIndicatorStatus::Directional);
        assert_eq!(result.direction, Some(Direction::Bullish));
        let volatility = result
            .families
            .iter()
            .find(|family| family.id == "volatility")
            .unwrap();
        assert_eq!(volatility.status, TopDownFamilyStatus::RiskContext);
        assert_eq!(
            volatility.frames[0].relation,
            FamilyFrameRelation::RiskContext
        );
    }

    #[test]
    fn opposing_family_contexts_are_mixed_not_averaged() {
        let result = analyze_top_down_families(&heatmap(vec![
            (
                "1h",
                vec![
                    family("trend", "1h", Some(50.0), "bullish"),
                    family("momentum", "1h", Some(-35.0), "bearish"),
                ],
            ),
            (
                "5m",
                vec![
                    family("trend", "5m", Some(42.0), "bullish"),
                    family("momentum", "5m", Some(-28.0), "bearish"),
                ],
            ),
        ]));
        assert_eq!(result.status, TopDownIndicatorStatus::Mixed);
        assert_eq!(result.direction, None);
        assert!(result.summary.contains("mixed top-down evidence"));
    }

    #[test]
    fn missing_family_readings_keep_their_timeframe_and_do_not_vote() {
        let result = analyze_top_down_families(&heatmap(vec![
            ("5m", vec![family("trend", "5m", Some(40.0), "bullish")]),
            (
                "15m",
                vec![family("momentum", "15m", Some(-25.0), "bearish")],
            ),
            ("1h", vec![family("trend", "1h", Some(35.0), "bullish")]),
        ]));
        let trend = result
            .families
            .iter()
            .find(|family| family.id == "trend")
            .unwrap();
        assert_eq!(trend.frames[1].timeframe, "15m");
        assert_eq!(trend.frames[1].relation, FamilyFrameRelation::Unavailable);
        assert_eq!(trend.conflicting_timeframes, Vec::<String>::new());
    }
}
