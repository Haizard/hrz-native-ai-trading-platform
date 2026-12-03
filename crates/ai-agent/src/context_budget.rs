//! Bounded, stage-oriented context sent to language models.
//!
//! Full tool results stay in the audit trace. This module creates a smaller
//! model-facing view so the thesis can use the platform's evidence without
//! replaying every overlapping report on every turn.

use crate::llm_client::{Message, Role};
use serde_json::{json, Map, Value};

const MAX_TOOL_RESULT_BYTES: usize = 4_000;
const MAX_MARKET_BRIEF_BYTES: usize = 8_000;
const MAX_HISTORY_BYTES: usize = 24_000;
const MAX_ARRAY_ITEMS: usize = 8;
const MAX_STRING_CHARS: usize = 360;
const MAX_DEPTH: usize = 6;

const MARKET_STATE_FIELDS: &[&str] = &[
    "symbol",
    "timeframe",
    "timestamp",
    "price",
    "delta",
    "cvd",
    "vwap",
    "above_vwap",
    "poc",
    "vah",
    "val",
    "in_value_area",
    "volume",
    "buy_volume",
    "sell_volume",
    "net_imbalance_volume",
    "divergence",
    "trend",
    "session",
    "session_vwap",
    "session_open",
    "session_delta",
    "breaks",
    "bars_since_break",
    "liquidity",
    "nearest_liquidity_above",
    "nearest_liquidity_below",
    "absorption",
    "imbalances",
    "provenance",
    "swing_highs",
    "swing_lows",
    "trade_ticks",
    "status",
    "reason",
];

const DISCOVERY_FRAME_FIELDS: &[&str] = &[
    "timeframe",
    "assessment",
    "higher_timeframe_context",
    "current_session",
    "sessions",
    "session_interactions",
    "price_zones",
    "auction_behaviors",
    "previous_state",
    "historical_next_state_patterns",
    "transition_validation",
];

const RESEARCH_FRAME_FIELDS: &[&str] = &[
    "timeframe",
    "findings",
    "scenario",
    "hurst_exponent",
    "multifractal",
    "extreme_value",
    "hawkes",
    "conformal_one_step_return",
    "bocpd_run_length",
    "advanced",
];

const HIERARCHY_FIELDS: &[&str] = &[
    "instrument_id",
    "discipline_id",
    "model_version",
    "timeframe_results",
    "conditioned_lower",
    "cross_timeframe_relationships",
    "lower_timeframe_candidates",
    "uncertainty",
    "evidence",
];

const CONCLUSION_FIELDS: &[&str] = &[
    "status",
    "direction",
    "direction_timeframe",
    "evidence_strength",
    "scanner_alignment",
    "structure_alignment",
    "markov_alignment",
    "pattern_alignment",
    "liquidity_alignment",
    "order_flow_alignment",
    "specialist_timeframe_conflict",
    "concept_alignment",
    "specialized_alignment",
    "specialized_timeframe_conflict",
    "calibration_availability",
    "calibration_frames",
    "regime_fusion",
    "summary",
];

/// Keep the large report in provenance, but send a bounded research brief to
/// the model. Master conclusions are organized in thesis reasoning order.
pub(crate) fn for_model(tool: &str, value: &Value) -> Value {
    let (mut projected, budget) = if tool == "analyze_market_conclusion" {
        (market_brief(value), MAX_MARKET_BRIEF_BYTES)
    } else {
        (compact_tree(value, 0), MAX_TOOL_RESULT_BYTES)
    };

    if tool != "analyze_market_conclusion" && projected != *value {
        let note = "Some nested detail, long text, or array items were omitted to fit context. Omitted evidence is unknown, not negative.";
        projected = match projected {
            Value::Object(mut object) => {
                object.insert("_context_note".into(), Value::String(note.into()));
                Value::Object(object)
            }
            result => json!({
                "_context_note": note,
                "result": result,
            }),
        };
    }

    let bytes = serialized_len(&projected);
    if bytes <= budget {
        return projected;
    }

    let fallback = json!({
        "context_truncated": true,
        "tool": tool,
        "original_result_bytes": serialized_len(value),
        "model_context_bytes": bytes,
        "instruction": "Required detail was omitted to fit the context budget. Call this tool with a narrower timeframe/lookback or request one relevant detail. Omitted evidence is unknown, not negative.",
        "full_result": "retained in the agent audit trace"
    });
    if serialized_len(&fallback) <= budget {
        fallback
    } else {
        json!({"context_truncated": true, "tool": tool})
    }
}

/// Keep the request and canonical research brief, then the newest complete
/// assistant/result exchanges that fit the message-history budget.
pub(crate) fn bounded_history(messages: &[Message]) -> Vec<Message> {
    if history_bytes(messages) <= MAX_HISTORY_BYTES || messages.len() < 3 {
        return messages.to_vec();
    }

    let mut fixed_count = 1;
    if messages.get(1).is_some_and(|message| {
        message
            .text()
            .starts_with("Canonical analyze_market_conclusion")
    }) {
        fixed_count = 2;
    }

    let fixed = &messages[..fixed_count.min(messages.len())];
    let mut chunks: Vec<&[Message]> = Vec::new();
    let mut chunk_start = fixed.len();
    for (index, message) in messages.iter().enumerate().skip(fixed.len()) {
        if index > chunk_start && message.role == Role::Assistant {
            chunks.push(&messages[chunk_start..index]);
            chunk_start = index;
        }
    }
    if chunk_start < messages.len() {
        chunks.push(&messages[chunk_start..]);
    }

    let mut retained = Vec::from(fixed);
    let mut retained_bytes = history_bytes(fixed);
    let mut newest_chunks = Vec::new();
    for chunk in chunks.into_iter().rev() {
        let chunk_bytes = history_bytes(chunk);
        if retained_bytes + chunk_bytes > MAX_HISTORY_BYTES && !newest_chunks.is_empty() {
            break;
        }
        newest_chunks.push(chunk);
        retained_bytes += chunk_bytes;
    }
    for chunk in newest_chunks.into_iter().rev() {
        retained.extend_from_slice(chunk);
    }
    retained
}

fn history_bytes(messages: &[Message]) -> usize {
    messages
        .iter()
        .flat_map(|message| &message.content)
        .map(|block| serde_json::to_vec(block).map_or(usize::MAX, |bytes| bytes.len()))
        .sum()
}

fn market_brief(value: &Value) -> Value {
    let frames = array_at(value, "/market_state_frames")
        .iter()
        .map(|frame| {
            let market_state = select_fields(
                frame.get("market_state").unwrap_or(&Value::Null),
                MARKET_STATE_FIELDS,
            );
            json!({
                "timeframe": frame.get("timeframe"),
                "status": frame.get("status"),
                "reason": frame.get("reason"),
                "trade_ticks": frame.pointer("/trade_ticks"),
                "market_state": compact_tree(&market_state, 0),
            })
        })
        .collect::<Vec<_>>();

    let research_lab = value.get("research_lab").unwrap_or(&Value::Null);
    let research_frames = array_at(research_lab, "/frame_reports")
        .iter()
        .map(|frame| compact_tree(&select_fields(frame, RESEARCH_FRAME_FIELDS), 0))
        .collect::<Vec<_>>();

    let discovery = value
        .pointer("/research_lab/market_state_discovery")
        .unwrap_or(&Value::Null);
    let discovery_frames = array_at(discovery, "/frames")
        .iter()
        .map(|frame| compact_tree(&select_fields(frame, DISCOVERY_FRAME_FIELDS), 0))
        .collect::<Vec<_>>();

    let opportunity = value.get("opportunity_unification").unwrap_or(&Value::Null);
    let opportunity = if opportunity.get("opportunities").is_some() {
        json!({
            "status": opportunity.get("status"),
            "policy": opportunity.get("policy"),
            "higher_timeframe_direction": opportunity.get("higher_timeframe_direction"),
            "higher_timeframes_confirmed": opportunity.get("higher_timeframes_confirmed"),
            "opportunities": opportunity.get("opportunities"),
        })
    } else {
        opportunity.clone()
    };

    json!({
        "symbol": value.get("symbol"),
        "analysis_order": value.get("analysis_order"),
        "research_brief": {
            "environment": {
                "conclusion": select_fields(
                    value.get("conclusion").unwrap_or(&Value::Null),
                    CONCLUSION_FIELDS,
                ),
                "statistical_hierarchy": compact_tree(
                    &select_fields(
                        value.get("top_down_market_context").unwrap_or(&Value::Null),
                        HIERARCHY_FIELDS,
                    ),
                    0,
                ),
                "structure_hierarchy": compact_tree(
                    &select_fields(
                        value.get("structure_context").unwrap_or(&Value::Null),
                        HIERARCHY_FIELDS,
                    ),
                    0,
                ),
                "markov_hierarchy": compact_tree(
                    value.get("markov_analysis").unwrap_or(&Value::Null),
                    0,
                ),
                "per_frame_market_state": frames,
            },
            "location": {
                "market_state_discovery": {
                    "limitations": compact_tree(
                        discovery.get("limitations").unwrap_or(&Value::Null),
                        0,
                    ),
                    "frames": discovery_frames,
                },
                "scanner_setup": compact_tree(
                    value.get("scanner_setup").unwrap_or(&Value::Null),
                    0,
                ),
                "specialized_setups": compact_tree(
                    value.get("specialized").unwrap_or(&Value::Null),
                    0,
                ),
                "specialist_zones_patterns_liquidity": compact_tree(
                    value
                        .pointer("/top_down_specialists/zones")
                        .unwrap_or(&Value::Null),
                    0,
                ),
            },
            "confirmation": {
                "specialist_evidence": compact_tree(
                    value
                        .get("top_down_specialists")
                        .unwrap_or(&Value::Null),
                    0,
                ),
                "indicator_alignment": compact_tree(
                    value.get("indicator_concepts").unwrap_or(&Value::Null),
                    0,
                ),
            },
            "research_context": {
                "consensus": compact_tree(
                    research_lab.get("consensus").unwrap_or(&Value::Null),
                    0,
                ),
                "findings": compact_tree(
                    research_lab.get("findings").unwrap_or(&Value::Null),
                    0,
                ),
                "frame_reports": research_frames,
                "cross_scale_dependencies": compact_tree(
                    research_lab.get("cross_scale_dependencies").unwrap_or(&Value::Null),
                    0,
                ),
                "cross_scale_advanced": compact_tree(
                    research_lab.get("cross_scale_advanced").unwrap_or(&Value::Null),
                    0,
                ),
                "limitations": compact_tree(
                    research_lab.get("limitations").unwrap_or(&Value::Null),
                    0,
                ),
                "jump_analysis": compact_tree(
                    value.get("jump_analysis").unwrap_or(&Value::Null),
                    0,
                ),
                "trade_timestamp_hawkes": compact_tree(
                    value
                        .get("trade_timestamp_hawkes")
                        .unwrap_or(&Value::Null),
                    0,
                ),
                "calibration": compact_tree(
                    value.get("calibration").unwrap_or(&Value::Null),
                    0,
                ),
                "platform_notes": compact_tree(
                    value.get("note").unwrap_or(&Value::Null),
                    0,
                ),
            },
            "other_context": {
                "opportunity_policy": compact_tree(&opportunity, 0),
                "market_data_limitations": compact_tree(
                    value.get("market_data_limitations").unwrap_or(&Value::Null),
                    0,
                ),
                "options_positioning": compact_tree(
                    value.get("options_positioning").unwrap_or(&Value::Null),
                    0,
                ),
                "forecast": compact_tree(
                    value.get("kronos_forecast").unwrap_or(&Value::Null),
                    0,
                ),
            },
        },
        "context_note": "This is a bounded, staged view of the full master report. Full tool results remain in provenance. Raw indicator heatmap series and excess nested detail are omitted; use focused tools when a specific detail matters. Missing or null fields and omitted evidence are unknown, not negative."
    })
}

fn select_fields(value: &Value, fields: &[&str]) -> Value {
    let Some(source) = value.as_object() else {
        return value.clone();
    };
    let mut selected = Map::new();
    for field in fields {
        if let Some(value) = source.get(*field) {
            selected.insert((*field).to_string(), value.clone());
        }
    }
    Value::Object(selected)
}

fn array_at<'a>(value: &'a Value, pointer: &str) -> &'a [Value] {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn compact_tree(value: &Value, depth: usize) -> Value {
    match value {
        Value::Array(values) => Value::Array(
            values
                .iter()
                .take(MAX_ARRAY_ITEMS)
                .map(|value| compact_tree(value, depth + 1))
                .collect(),
        ),
        Value::Object(values) if depth >= MAX_DEPTH => json!({
            "detail_omitted": true,
            "object_fields": values.len(),
        }),
        Value::Object(values) => {
            let mut compacted = Map::new();
            for (key, value) in values {
                compacted.insert(key.clone(), compact_tree(value, depth + 1));
            }
            Value::Object(compacted)
        }
        Value::String(value) if value.chars().count() > MAX_STRING_CHARS => {
            let mut compacted: String = value.chars().take(MAX_STRING_CHARS).collect();
            compacted.push_str(" [context shortened]");
            Value::String(compacted)
        }
        _ => value.clone(),
    }
}

fn serialized_len(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_report_is_projected_into_staged_thesis_context() {
        let report = json!({
            "symbol": "BTCUSDT",
            "analysis_order": "coarse_to_fine",
            "conclusion": {"status": "mixed", "direction": "bullish", "summary": "mixed evidence"},
            "top_down_market_context": {
                "timeframe_results": [{"timeframe": "1h", "direction": "bullish"}],
                "conditioned_lower": {"timeframe": "5m", "direction": "neutral"},
                "oversized_unused": "remove".repeat(1_000),
            },
            "structure_context": null,
            "markov_analysis": {"status": "available", "report": {"frames": []}},
            "market_state_frames": [{
                "timeframe": "5m",
                "status": "available",
                "trade_ticks": {"status": "unavailable"},
                "market_state": {
                    "price": 100.0,
                    "delta": 4.0,
                    "buy_volume": 12.0,
                    "absorption": [{"price_level": 99.5, "side": "buy"}],
                    "unneeded_series": [1, 2, 3, 4]
                }
            }],
            "research_lab": {
                "consensus": "neutral",
                "findings": [{"engine": "market_state", "direction": "neutral"}],
                "frame_reports": [{"timeframe": "5m", "findings": [], "advanced": {}}],
                "market_state_discovery": {
                    "limitations": ["fixed-rule labels"],
                    "frames": [{
                        "timeframe": "5m",
                        "assessment": {"state": "balanced"},
                        "price_zones": [{"label": "prior_high", "low": 100.0, "high": 101.0}]
                    }]
                }
            },
            "scanner_setup": {"direction": "bullish"},
            "specialized": null,
            "top_down_specialists": {"zones": [{"timeframe": "5m"}], "order_flow": {"status": "unknown"}},
            "indicator_heatmap": {"large": "remove".repeat(1_000)},
            "indicator_concepts": {"status": "mixed"},
            "jump_analysis": {},
            "trade_timestamp_hawkes": [{"timeframe": "5m", "status": "unavailable"}],
            "calibration": null,
            "note": "research caveats",
            "market_data_limitations": [],
            "options_positioning": {"status": "unavailable"},
            "kronos_forecast": {"status": "not_requested"}
        });

        let brief = for_model("analyze_market_conclusion", &report);
        assert!(brief["research_brief"]["environment"]["conclusion"]["summary"].is_string());
        assert!(brief["research_brief"]["location"]["market_state_discovery"]["frames"].is_array());
        assert!(
            brief["research_brief"]["confirmation"]["specialist_evidence"]["order_flow"]
                .is_object()
        );
        assert_eq!(
            brief["research_brief"]["environment"]["per_frame_market_state"][0]["market_state"]
                ["buy_volume"],
            12.0
        );
        assert!(brief["research_brief"]["research_context"]["trade_timestamp_hawkes"].is_array());
        assert!(brief["context_note"]
            .as_str()
            .unwrap()
            .contains("Full tool results remain"));
        assert!(brief.get("indicator_heatmap").is_none());
        assert!(serialized_len(&brief) <= MAX_MARKET_BRIEF_BYTES);
    }

    #[test]
    fn generic_results_bound_long_arrays_and_nested_values() {
        let result = json!({
            "candles": (0..100).map(|index| json!({"close": index})).collect::<Vec<_>>(),
            "notes": "detail ".repeat(1_000),
        });
        let context = for_model("get_candles", &result);
        assert_eq!(
            context["candles"].as_array().unwrap().len(),
            MAX_ARRAY_ITEMS
        );
        assert!(context["notes"].as_str().unwrap().chars().count() < 500);
        assert!(context["_context_note"]
            .as_str()
            .unwrap()
            .contains("unknown, not negative"));
        assert!(serialized_len(&context) <= MAX_TOOL_RESULT_BYTES);
        assert!(serialized_len(&context) < serialized_len(&result));

        let array_context = for_model("array_tool", &json!((0..100).collect::<Vec<_>>()));
        assert_eq!(
            array_context["result"].as_array().unwrap().len(),
            MAX_ARRAY_ITEMS
        );
        assert!(array_context["_context_note"].is_string());
    }

    #[test]
    fn oversized_master_report_fails_closed_with_an_unknown_omission_notice() {
        let large_detail = (0..100)
            .map(|index| {
                (
                    format!("field_{index}"),
                    Value::String("detail ".repeat(100)),
                )
            })
            .collect::<Map<String, Value>>();
        let report = json!({
            "symbol": "BTCUSDT",
            "top_down_specialists": Value::Object(large_detail),
        });
        let context = for_model("analyze_market_conclusion", &report);
        assert_eq!(context["context_truncated"], true);
        assert!(context["instruction"]
            .as_str()
            .unwrap()
            .contains("unknown, not negative"));
        assert!(serialized_len(&context) <= MAX_MARKET_BRIEF_BYTES);
    }

    #[test]
    fn history_keeps_original_request_brief_and_newest_complete_exchange() {
        let messages = vec![
            Message::user("original request"),
            Message::user("Canonical analyze_market_conclusion brief"),
            Message::assistant("old tool call"),
            Message::user("old tool result ".repeat(2_000)),
            Message::assistant("recent tool call"),
            Message::user("recent tool result"),
        ];
        let bounded = bounded_history(&messages);
        assert_eq!(bounded[0].text(), "original request");
        assert_eq!(
            bounded[1].text(),
            "Canonical analyze_market_conclusion brief"
        );
        assert!(bounded
            .iter()
            .any(|message| message.text() == "recent tool call"));
        assert!(bounded
            .iter()
            .any(|message| message.text() == "recent tool result"));
        assert!(!bounded
            .iter()
            .any(|message| message.text().contains("old tool result")));
        assert!(history_bytes(&bounded) <= MAX_HISTORY_BYTES);
    }
}
