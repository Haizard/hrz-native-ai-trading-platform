//! Loop LLM for the platform algo bot.
//!
//! The deterministic pipeline (slaves -> fusion -> executor) stays
//! authoritative for risk. When an LLM is configured for the loop it reviews
//! one decision at a time and may only:
//!
//! * veto a deterministic BUY/SELL (downgraded to WAIT), or
//! * propose an entry while fusion says WAIT (upgraded to BUY/SELL).
//!
//! It can never override a hard gate (kill switch, slave veto, missing data,
//! NO_TRADE), never touches sizing, stops or risk limits, and never runs when
//! no model is configured or the call fails -- the deterministic decision is
//! then kept exactly as it was. Every verdict is written into the decision's
//! audit payload so `/platform/algo/decisions` shows what the model said.

use std::sync::Arc;
use std::time::Duration;

use ai_agent::llm_client::{LlmClient, LlmRequest, Message};
use ai_agent::providers::{OpenAiCompatClient, OpenAiCompatConfig, ProviderId};
use analytics_core::types::{Candle, Timeframe};
use platform_algo::{MasterDecision, SlaveDirection, TradeDecision};
use serde::{Deserialize, Serialize};

/// Master switch. Anything other than `true` leaves the loop untouched.
pub const ENV_ENABLED: &str = "PLATFORM_ALGO_LLM_ENABLED";
/// Provider wire name; `openrouter` by default.
pub const ENV_PROVIDER: &str = "PLATFORM_ALGO_LLM_PROVIDER";
/// Model id as the provider spells it.
pub const ENV_MODEL: &str = "PLATFORM_ALGO_LLM_MODEL";
/// API key for the loop model. This is the only key the loop ever reads.
pub const ENV_API_KEY: &str = "PLATFORM_ALGO_LLM_API_KEY";
/// Accepted alternative spelling when the provider is OpenRouter.
pub const ENV_OPENROUTER_KEY: &str = "OPENROUTER_API_KEY";
/// Optional base URL override (no trailing slash).
pub const ENV_BASE_URL: &str = "PLATFORM_ALGO_LLM_BASE_URL";
/// Per-call timeout in seconds.
pub const ENV_TIMEOUT_SECS: &str = "PLATFORM_ALGO_LLM_TIMEOUT_SECS";
/// Upper bound on model calls inside one run.
pub const ENV_MAX_CALLS: &str = "PLATFORM_ALGO_LLM_MAX_CALLS_PER_RUN";
/// Confidence an entry proposal must reach before it can be applied.
pub const ENV_MIN_CONFIDENCE: &str = "PLATFORM_ALGO_LLM_MIN_CONFIDENCE";

const SYSTEM_PROMPT: &str = "You are the entry reviewer inside a systematic trading bot. \
You receive the deterministic slave votes, the fusion outcome and a compact \
description of recent price behaviour. You may only do one of three things: \
(1) propose_entry -- you believe the evidence justifies opening a position in \
the given side; (2) veto -- the deterministic BUY/SELL is not justified by the \
evidence; (3) none -- no opinion. You cannot change position size, stops, \
targets or risk limits, and you cannot override a kill switch, a slave veto or \
missing data. Judge whether the slave votes and the price behaviour are \
coherent; never invent data that is not in the payload. Answer with one JSON \
object and nothing else: {\"action\":\"propose_entry|veto|none\",\
\"side\":\"buy|sell\",\"confidence\":0.0-1.0,\"reason\":\"<= 2 sentences\",\
\"evidence\":[\"short observations\"]}.";

/// Configuration for the loop model. Holds the key; never logs it.
#[derive(Debug, Clone)]
pub struct LoopLlmConfig {
    /// Provider this loop talks to.
    pub provider: ProviderId,
    /// Model id.
    pub model: String,
    /// API key.
    pub api_key: String,
    /// Optional base URL override.
    pub base_url: Option<String>,
    /// Per-call timeout in seconds.
    pub timeout_secs: u64,
    /// Maximum model calls per run.
    pub max_calls_per_run: u32,
    /// Confidence floor for an entry proposal.
    pub min_confidence: f64,
}

impl LoopLlmConfig {
    /// Build from already-resolved values. `None` when the configuration can
    /// never work: unknown provider, blank model or blank key.
    #[must_use]
    pub fn from_parts(
        provider_name: &str,
        model: &str,
        api_key: &str,
        base_url: Option<&str>,
        timeout_secs: Option<u64>,
        max_calls_per_run: Option<u32>,
        min_confidence: Option<f64>,
    ) -> Option<Self> {
        let provider = ProviderId::from_name(provider_name)?;
        let model = model.trim();
        let api_key = api_key.trim();
        if model.is_empty() || api_key.is_empty() {
            return None;
        }
        Some(Self {
            provider,
            model: model.to_string(),
            api_key: api_key.to_string(),
            base_url: base_url
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            timeout_secs: timeout_secs.unwrap_or(8).clamp(2, 60),
            max_calls_per_run: max_calls_per_run.unwrap_or(6).min(50),
            min_confidence: min_confidence.unwrap_or(0.6).clamp(0.0, 1.0),
        })
    }

    /// Read the loop configuration from the environment.
    ///
    /// `None` unless `PLATFORM_ALGO_LLM_ENABLED=true` and a usable
    /// provider/model/key triple is present, so an unconfigured deployment
    /// behaves exactly as before.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        if std::env::var(ENV_ENABLED).ok().as_deref() != Some("true") {
            return None;
        }
        let provider_name =
            std::env::var(ENV_PROVIDER).unwrap_or_else(|_| "openrouter".to_string());
        let provider = ProviderId::from_name(&provider_name)?;
        let model = std::env::var(ENV_MODEL)
            .unwrap_or_else(|_| provider.default_model().to_string());
        let api_key = std::env::var(ENV_API_KEY)
            .ok()
            .or_else(|| {
                (provider == ProviderId::OpenRouter)
                    .then(|| std::env::var(ENV_OPENROUTER_KEY).ok())
                    .flatten()
            })
            .unwrap_or_default();
        let base_url = std::env::var(ENV_BASE_URL).ok();
        let timeout = std::env::var(ENV_TIMEOUT_SECS)
            .ok()
            .and_then(|value| value.trim().parse().ok());
        let max_calls = std::env::var(ENV_MAX_CALLS)
            .ok()
            .and_then(|value| value.trim().parse().ok());
        let min_confidence = std::env::var(ENV_MIN_CONFIDENCE)
            .ok()
            .and_then(|value| value.trim().parse().ok());
        Self::from_parts(
            &provider_name,
            &model,
            &api_key,
            base_url.as_deref(),
            timeout,
            max_calls,
            min_confidence,
        )
    }

    /// Provider and model, for logs and audit records. Never the key.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}({})", self.provider.wire_name(), self.model)
    }

    fn client(&self) -> Option<Arc<dyn LlmClient>> {
        let mut config =
            OpenAiCompatConfig::for_provider(self.provider, &self.model, &self.api_key);
        if let Some(base) = &self.base_url {
            config.base_url = base.clone();
        }
        config.timeout_secs = self.timeout_secs;
        OpenAiCompatClient::new(config)
            .ok()
            .map(|client| Arc::new(client) as Arc<dyn LlmClient>)
    }

    /// Ask the model for one verdict. Any failure is an `Err`; the caller
    /// keeps the deterministic decision.
    ///
    /// # Errors
    /// When the client cannot be built, the call fails or times out, or the
    /// reply is not a valid verdict.
    pub async fn review(&self, brief: &serde_json::Value) -> Result<LoopLlmVerdict, String> {
        let client = self
            .client()
            .ok_or_else(|| "loop llm client could not be built".to_string())?;
        let request = LlmRequest {
            system: Some(SYSTEM_PROMPT.to_string()),
            messages: vec![Message::user(brief.to_string())],
            tools: Vec::new(),
            tool_choice: None,
            max_tokens: 512,
            temperature: 0.0,
        };
        let budget = self.timeout_secs.saturating_add(2);
        let response = tokio::time::timeout(Duration::from_secs(budget), client.complete(request))
            .await
            .map_err(|_| format!("loop llm timed out after {budget}s"))?
            .map_err(|error| format!("loop llm call failed: {error}"))?;
        parse_verdict(&response.text())
    }

    /// One generic completion, used by the strategy lab.
    ///
    /// The lab asks for larger answers than the entry reviewer, so the budget
    /// is the configured timeout plus a fixed allowance.
    ///
    /// # Errors
    /// When the client cannot be built, the call fails or times out.
    pub async fn complete(&self, system: &str, user: &str, max_tokens: u32) -> Result<String, String> {
        let client = self
            .client()
            .ok_or_else(|| "loop llm client could not be built".to_string())?;
        let request = LlmRequest {
            system: Some(system.to_string()),
            messages: vec![Message::user(user.to_string())],
            tools: Vec::new(),
            tool_choice: None,
            max_tokens: max_tokens.clamp(64, 4096),
            temperature: 0.0,
        };
        let budget = self.timeout_secs.saturating_add(20);
        let response = tokio::time::timeout(Duration::from_secs(budget), client.complete(request))
            .await
            .map_err(|_| format!("loop llm timed out after {budget}s"))?
            .map_err(|error| format!("loop llm call failed: {error}"))?;
        Ok(response.text())
    }
}

/// What the model wants to happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopLlmAction {
    /// Open a position in `side`.
    ProposeEntry,
    /// Do not take the deterministic trade.
    Veto,
    /// No opinion.
    None,
}

/// One validated model verdict.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoopLlmVerdict {
    /// Requested action.
    pub action: LoopLlmAction,
    /// `buy` or `sell` when the action needs a side.
    #[serde(default)]
    pub side: Option<String>,
    /// Model confidence 0..1.
    #[serde(default)]
    pub confidence: f64,
    /// Short justification.
    #[serde(default)]
    pub reason: String,
    /// Short observations the model relied on.
    #[serde(default)]
    pub evidence: Vec<String>,
}

/// What the verdict did to the decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// The decision is unchanged.
    Unchanged,
    /// A deterministic BUY/SELL became WAIT.
    Vetoed,
    /// A WAIT became BUY/SELL.
    Upgraded,
    /// The verdict was refused by a hard gate or a safety rule.
    Blocked,
}

/// Parse and validate a model reply. Prose around the JSON object is tolerated;
/// anything else is an error rather than a guess.
pub fn parse_verdict(text: &str) -> Result<LoopLlmVerdict, String> {
    let start = text
        .find('{')
        .ok_or_else(|| "no JSON object in the model reply".to_string())?;
    let end = text
        .rfind('}')
        .ok_or_else(|| "no JSON object in the model reply".to_string())?;
    if end < start {
        return Err("malformed JSON object in the model reply".to_string());
    }
    let raw: serde_json::Value = serde_json::from_str(&text[start..=end])
        .map_err(|error| format!("model reply is not JSON: {error}"))?;
    let mut verdict: LoopLlmVerdict = serde_json::from_value(raw)
        .map_err(|error| format!("model reply does not match the verdict schema: {error}"))?;
    verdict.side = verdict
        .side
        .map(|side| side.trim().to_ascii_lowercase())
        .filter(|side| !side.is_empty());
    verdict.reason = truncate(&verdict.reason, 400);
    verdict.evidence = verdict
        .evidence
        .into_iter()
        .map(|item| truncate(&item, 160))
        .take(12)
        .collect();
    if !verdict.confidence.is_finite() {
        return Err("verdict confidence is not a number".to_string());
    }
    verdict.confidence = verdict.confidence.clamp(0.0, 1.0);
    if verdict.action == LoopLlmAction::ProposeEntry
        && !matches!(verdict.side.as_deref(), Some("buy" | "sell"))
    {
        return Err("propose_entry requires side \"buy\" or \"sell\"".to_string());
    }
    Ok(verdict)
}

/// Apply a verdict to a decision and record it in the audit payload.
///
/// The hard gates win: a NO_TRADE decision, an active kill switch, a slave
/// veto, no usable voting data, or an already-open position on the symbol
/// cannot be overridden.
pub fn apply_verdict(
    decision: &mut MasterDecision,
    verdict: &LoopLlmVerdict,
    min_confidence: f64,
    has_open_position: bool,
) -> Applied {
    let applied = apply_inner(decision, verdict, min_confidence, has_open_position);
    record(decision, verdict, applied);
    applied
}

fn apply_inner(
    decision: &mut MasterDecision,
    verdict: &LoopLlmVerdict,
    min_confidence: f64,
    has_open_position: bool,
) -> Applied {
    if let Some(reason) = hard_gate_reason(decision) {
        if verdict.action != LoopLlmAction::None {
            decision
                .disagreements
                .push(format!("llm verdict ignored: {reason}"));
        }
        return Applied::Blocked;
    }
    match (decision.decision, verdict.action) {
        (TradeDecision::Buy | TradeDecision::Sell, LoopLlmAction::Veto) => {
            decision.decision = TradeDecision::Wait;
            decision
                .disagreements
                .push(format!("llm veto: {}", verdict.reason));
            Applied::Vetoed
        }
        (TradeDecision::Buy | TradeDecision::Sell, LoopLlmAction::ProposeEntry) => {
            match side_of(verdict) {
                Some(side) if side == decision.decision => Applied::Unchanged,
                Some(_) => {
                    decision.decision = TradeDecision::Wait;
                    decision.disagreements.push(format!(
                        "llm proposed the opposite side => WAIT: {}",
                        verdict.reason
                    ));
                    Applied::Vetoed
                }
                None => Applied::Unchanged,
            }
        }
        (TradeDecision::Wait, LoopLlmAction::ProposeEntry) => {
            let Some(side) = side_of(verdict) else {
                return Applied::Unchanged;
            };
            if has_open_position {
                decision.disagreements.push(
                    "llm entry proposal ignored: the symbol already has an open position"
                        .to_string(),
                );
                return Applied::Blocked;
            }
            if verdict.confidence < min_confidence {
                decision.disagreements.push(format!(
                    "llm entry proposal below the confidence floor ({:.2} < {:.2})",
                    verdict.confidence, min_confidence
                ));
                return Applied::Unchanged;
            }
            decision.decision = side;
            decision.disagreements.push(format!(
                "llm proposed entry ({:.2}): {}",
                verdict.confidence, verdict.reason
            ));
            Applied::Upgraded
        }
        _ => Applied::Unchanged,
    }
}

fn hard_gate_reason(decision: &MasterDecision) -> Option<&'static str> {
    if decision.decision == TradeDecision::NoTrade {
        return Some("the deterministic decision is NO_TRADE (risk or data gate)");
    }
    let explanation = &decision.explanation;
    if explanation.get("kill_switch").and_then(serde_json::Value::as_bool) == Some(true) {
        return Some("the kill switch is active");
    }
    if explanation
        .get("veto_reasons")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|reasons| !reasons.is_empty())
    {
        return Some("a slave veto is active");
    }
    if explanation
        .get("voting_count")
        .and_then(serde_json::Value::as_u64)
        == Some(0)
    {
        return Some("there is no usable voting data");
    }
    None
}

fn side_of(verdict: &LoopLlmVerdict) -> Option<TradeDecision> {
    match verdict.side.as_deref() {
        Some("buy") => Some(TradeDecision::Buy),
        Some("sell") => Some(TradeDecision::Sell),
        _ => None,
    }
}

fn record(decision: &mut MasterDecision, verdict: &LoopLlmVerdict, applied: Applied) {
    let payload = serde_json::json!({
        "available": true,
        "action": verdict.action,
        "side": verdict.side,
        "confidence": verdict.confidence,
        "reason": verdict.reason,
        "evidence": verdict.evidence,
        "applied": format!("{applied:?}"),
    });
    if let Some(object) = decision.explanation.as_object_mut() {
        object.insert("llm".to_string(), payload);
    } else {
        decision.explanation = serde_json::json!({ "llm": payload });
    }
}

/// One timeframe's recent price behaviour, as sent to the model.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PriceFrame {
    /// Timeframe label.
    pub timeframe: String,
    /// Bars inspected.
    pub bars: usize,
    /// Latest close.
    pub last_close: f64,
    /// Percent change across the inspected window.
    pub change_pct: f64,
    /// Highest high in the window.
    pub high: f64,
    /// Lowest low in the window.
    pub low: f64,
    /// The five most recent closes, oldest first.
    pub recent_closes: Vec<f64>,
}

/// Summarise the last 20 bars of every ladder timeframe.
#[must_use]
pub fn price_frames(series: &[(Timeframe, Vec<Candle>)], ladder: &[Timeframe]) -> Vec<PriceFrame> {
    let mut frames = Vec::new();
    for (timeframe, candles) in series.iter().filter(|(tf, _)| ladder.contains(tf)) {
        let window: Vec<&Candle> = candles.iter().rev().take(20).collect();
        let Some(newest) = window.first() else {
            continue;
        };
        let oldest = window[window.len() - 1];
        let high = window
            .iter()
            .map(|candle| candle.high)
            .fold(f64::MIN, f64::max);
        let low = window
            .iter()
            .map(|candle| candle.low)
            .fold(f64::MAX, f64::min);
        let change_pct = if oldest.close > 0.0 {
            (newest.close - oldest.close) / oldest.close * 100.0
        } else {
            0.0
        };
        let mut recent_closes: Vec<f64> = window
            .iter()
            .take(5)
            .map(|candle| round(candle.close, 6))
            .collect();
        recent_closes.reverse();
        frames.push(PriceFrame {
            timeframe: timeframe.to_string(),
            bars: window.len(),
            last_close: round(newest.close, 6),
            change_pct: round(change_pct, 3),
            high: round(high, 6),
            low: round(low, 6),
            recent_closes,
        });
    }
    frames
}

/// The payload the model sees: fusion outcome, gates, slave votes and price
/// behaviour. Bounded on purpose -- notes are truncated and frames capped.
#[must_use]
pub fn build_brief(
    symbol: &str,
    decision: &MasterDecision,
    frames: &[PriceFrame],
    has_open_position: bool,
    extra_context: Option<&serde_json::Value>,
) -> serde_json::Value {
    let slaves: Vec<serde_json::Value> = decision
        .slave_reports
        .iter()
        .map(|report| {
            let per_frame: Vec<serde_json::Value> = report
                .per_frame
                .iter()
                .take(8)
                .map(|frame| {
                    serde_json::json!({
                        "timeframe": frame.timeframe,
                        "bias": direction_label(frame.bias),
                        "strength": round(frame.strength, 2),
                        "notes": frame.notes.iter().take(3)
                            .map(|note| truncate(note, 120))
                            .collect::<Vec<_>>(),
                    })
                })
                .collect();
            serde_json::json!({
                "slave_id": report.slave_id,
                "direction": direction_label(report.direction),
                "strength": round(report.strength, 2),
                "confidence": round(report.confidence, 2),
                "votes": report.vote_eligible,
                "veto": report.veto,
                "frames": per_frame,
                "setup": report.setup.as_ref().map(|setup| truncate(&setup.to_string(), 300)),
                "limitations": report.limitations.iter().take(3)
                    .map(|item| truncate(item, 120))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    let explanation = &decision.explanation;
    serde_json::json!({
        "symbol": symbol,
        "fusion": {
            "decision": decision.decision,
            "score": round(decision.score, 3),
            "confidence": round(decision.confidence, 3),
            "used_sources": decision.used_sources,
            "ignored_sources": decision.ignored_sources,
            "disagreements": decision.disagreements,
            "gates": explanation.get("ensemble").cloned().unwrap_or(serde_json::Value::Null),
            "voting_count": explanation.get("voting_count").cloned().unwrap_or(serde_json::Value::Null),
            "category_counts": explanation.get("category_counts").cloned().unwrap_or(serde_json::Value::Null),
            "htf_bias": explanation.get("htf_bias").cloned().unwrap_or(serde_json::Value::Null),
            "ltf_bias": explanation.get("ltf_bias").cloned().unwrap_or(serde_json::Value::Null),
            "ltf_trigger": explanation.get("ltf_trigger").cloned().unwrap_or(serde_json::Value::Null),
            "veto_reasons": explanation.get("veto_reasons").cloned().unwrap_or(serde_json::Value::Null),
        },
        "price_behaviour": frames,
        "open_position": has_open_position,
        "slaves": slaves,
        "extra_context": extra_context,
        "answer_schema": {
            "action": "propose_entry | veto | none",
            "side": "buy | sell (required for propose_entry)",
            "confidence": "0.0 - 1.0",
            "reason": "short justification",
            "evidence": ["short observations"],
        },
    })
}

fn direction_label(direction: SlaveDirection) -> &'static str {
    match direction {
        SlaveDirection::Bullish => "bullish",
        SlaveDirection::Bearish => "bearish",
        SlaveDirection::Neutral => "neutral",
        SlaveDirection::Unknown => "unknown",
    }
}

fn round(value: f64, decimals: u32) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let factor = 10f64.powi(i32::try_from(decimals).unwrap_or(0));
    (value * factor).round() / factor
}

fn truncate(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision(decision: TradeDecision, explanation: serde_json::Value) -> MasterDecision {
        MasterDecision {
            symbol: "BTCUSDT".to_string(),
            as_of_ns: 1,
            decision,
            score: 0.4,
            confidence: 0.5,
            used_sources: vec!["structure".to_string()],
            ignored_sources: Vec::new(),
            disagreements: Vec::new(),
            explanation,
            slave_reports: Vec::new(),
        }
    }

    fn healthy_explanation() -> serde_json::Value {
        serde_json::json!({
            "ensemble": ["insufficient voting quorum: 2 < 3"],
            "voting_count": 2,
            "category_counts": {"model": 1, "concept": 1, "orderflow": 0},
            "veto_reasons": [],
            "kill_switch": false,
        })
    }

    fn verdict(action: LoopLlmAction, side: Option<&str>, confidence: f64) -> LoopLlmVerdict {
        LoopLlmVerdict {
            action,
            side: side.map(str::to_string),
            confidence,
            reason: "votes and price agree".to_string(),
            evidence: vec!["structure bullish".to_string()],
        }
    }

    #[test]
    fn parses_a_verdict_wrapped_in_prose() {
        let parsed = parse_verdict(
            "sure: {\"action\":\"propose_entry\",\"side\":\"Buy\",\"confidence\":0.82,\"reason\":\"  aligned  \",\"evidence\":[\"a\"]} done",
        )
        .expect("verdict parses");
        assert_eq!(parsed.action, LoopLlmAction::ProposeEntry);
        assert_eq!(parsed.side.as_deref(), Some("buy"));
        assert_eq!(parsed.reason, "aligned");
    }

    #[test]
    fn rejects_an_entry_proposal_without_a_side() {
        assert!(parse_verdict("{\"action\":\"propose_entry\",\"confidence\":0.9}").is_err());
    }

    #[test]
    fn rejects_a_reply_that_is_not_json() {
        assert!(parse_verdict("I think you should buy").is_err());
    }

    #[test]
    fn veto_downgrades_a_deterministic_buy() {
        let mut d = decision(TradeDecision::Buy, healthy_explanation());
        let applied = apply_verdict(
            &mut d,
            &verdict(LoopLlmAction::Veto, None, 0.7),
            0.6,
            false,
        );
        assert_eq!(applied, Applied::Vetoed);
        assert_eq!(d.decision, TradeDecision::Wait);
        assert_eq!(d.explanation["llm"]["applied"], "Vetoed");
    }

    #[test]
    fn entry_proposal_upgrades_a_wait_above_the_floor() {
        let mut d = decision(TradeDecision::Wait, healthy_explanation());
        let applied = apply_verdict(
            &mut d,
            &verdict(LoopLlmAction::ProposeEntry, Some("sell"), 0.8),
            0.6,
            false,
        );
        assert_eq!(applied, Applied::Upgraded);
        assert_eq!(d.decision, TradeDecision::Sell);
    }

    #[test]
    fn entry_proposal_below_the_floor_is_ignored() {
        let mut d = decision(TradeDecision::Wait, healthy_explanation());
        let applied = apply_verdict(
            &mut d,
            &verdict(LoopLlmAction::ProposeEntry, Some("buy"), 0.2),
            0.6,
            false,
        );
        assert_eq!(applied, Applied::Unchanged);
        assert_eq!(d.decision, TradeDecision::Wait);
    }

    #[test]
    fn entry_proposal_is_refused_when_a_position_is_open() {
        let mut d = decision(TradeDecision::Wait, healthy_explanation());
        let applied = apply_verdict(
            &mut d,
            &verdict(LoopLlmAction::ProposeEntry, Some("buy"), 0.9),
            0.6,
            true,
        );
        assert_eq!(applied, Applied::Blocked);
        assert_eq!(d.decision, TradeDecision::Wait);
    }

    #[test]
    fn hard_gates_cannot_be_overridden() {
        let mut no_trade = decision(TradeDecision::NoTrade, healthy_explanation());
        assert_eq!(
            apply_verdict(
                &mut no_trade,
                &verdict(LoopLlmAction::ProposeEntry, Some("buy"), 0.99),
                0.6,
                false
            ),
            Applied::Blocked
        );
        assert_eq!(no_trade.decision, TradeDecision::NoTrade);

        let mut vetoed = decision(
            TradeDecision::Wait,
            serde_json::json!({"voting_count": 5, "veto_reasons": ["volatility: veto"]}),
        );
        assert_eq!(
            apply_verdict(
                &mut vetoed,
                &verdict(LoopLlmAction::ProposeEntry, Some("buy"), 0.99),
                0.6,
                false
            ),
            Applied::Blocked
        );

        let mut killed = decision(
            TradeDecision::Wait,
            serde_json::json!({"voting_count": 5, "kill_switch": true}),
        );
        assert_eq!(
            apply_verdict(
                &mut killed,
                &verdict(LoopLlmAction::ProposeEntry, Some("buy"), 0.99),
                0.6,
                false
            ),
            Applied::Blocked
        );

        let mut no_data = decision(TradeDecision::Wait, serde_json::json!({"voting_count": 0}));
        assert_eq!(
            apply_verdict(
                &mut no_data,
                &verdict(LoopLlmAction::ProposeEntry, Some("buy"), 0.99),
                0.6,
                false
            ),
            Applied::Blocked
        );
    }

    #[test]
    fn opposite_side_proposal_becomes_a_veto() {
        let mut d = decision(TradeDecision::Buy, healthy_explanation());
        let applied = apply_verdict(
            &mut d,
            &verdict(LoopLlmAction::ProposeEntry, Some("sell"), 0.9),
            0.6,
            false,
        );
        assert_eq!(applied, Applied::Vetoed);
        assert_eq!(d.decision, TradeDecision::Wait);
    }

    #[test]
    fn config_needs_a_provider_model_and_key() {
        assert!(LoopLlmConfig::from_parts("openrouter", "", "key", None, None, None, None).is_none());
        assert!(LoopLlmConfig::from_parts("openrouter", "m", "  ", None, None, None, None).is_none());
        assert!(LoopLlmConfig::from_parts("nope", "m", "key", None, None, None, None).is_none());
        let cfg = LoopLlmConfig::from_parts(
            "openrouter",
            " deepseek/deepseek-v4.1-flash-1214 ",
            "key",
            Some(" https://openrouter.ai/api/v1 "),
            Some(900),
            Some(99),
            Some(4.0),
        )
        .expect("configuration is usable");
        assert_eq!(cfg.model, "deepseek/deepseek-v4.1-flash-1214");
        assert_eq!(cfg.base_url.as_deref(), Some("https://openrouter.ai/api/v1"));
        assert_eq!(cfg.timeout_secs, 60);
        assert_eq!(cfg.max_calls_per_run, 50);
        assert!((cfg.min_confidence - 1.0).abs() < f64::EPSILON);
        assert_eq!(cfg.label(), "openrouter(deepseek/deepseek-v4.1-flash-1214)");
    }

    #[test]
    fn price_frames_summarise_the_window() {
        let candles: Vec<Candle> = (0..25)
            .map(|i| Candle {
                symbol: "BTCUSDT".to_string(),
                timeframe: Timeframe::M5,
                open_time: i * 300_000_000_000,
                open: 100.0 + i as f64,
                high: 101.0 + i as f64,
                low: 99.0 + i as f64,
                close: 100.5 + i as f64,
                volume: 1.0,
                buy_volume: 0.6,
                sell_volume: 0.4,
            })
            .collect();
        let frames = price_frames(&[(Timeframe::M5, candles)], &[Timeframe::M5]);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].bars, 20);
        assert_eq!(frames[0].recent_closes.len(), 5);
        assert!(frames[0].high >= frames[0].last_close);
        assert!(frames[0].low <= frames[0].last_close);
    }

    #[test]
    fn brief_carries_votes_gates_and_price() {
        let d = decision(TradeDecision::Wait, healthy_explanation());
        let brief = build_brief("BTCUSDT", &d, &[], false, None);
        assert_eq!(brief["symbol"], "BTCUSDT");
        assert_eq!(brief["fusion"]["decision"], "WAIT");
        assert_eq!(brief["fusion"]["voting_count"], 2);
        assert!(brief["slaves"].as_array().is_some());
        assert!(brief["answer_schema"]["action"].is_string());
    }
}
