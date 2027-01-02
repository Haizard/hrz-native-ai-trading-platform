//! Runtime-registered slaves.
//!
//! Built-in slaves are compiled into the binary. A lab-discovered strategy is
//! data instead: it is stored as a DynamicSlaveSpec and turned into a Slave at
//! run time, which is what lets a promoted research result vote in the bot
//! without shipping a new binary.
//!
//! Two kinds exist. 'rules' is a small declarative condition set evaluated
//! against completed candles -- deterministic, auditable, and unable to run
//! anything beyond the fixed indicator set below. 'pine' vets a Pine-lite
//! script once and evaluates it headlessly on the chosen frame, reading the
//! last bar's entry intents for direction and an optional 'strength' plot for
//! conviction.
//!
//! Every id must start with ID_PREFIX, so a stored row can never shadow a
//! built-in slave or collide with the pinned roster. A strategy that has no
//! opinion reports 'unavailable' rather than neutral, so it can never pad the
//! voting quorum.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use analytics_core::types::Candle;
use serde::{Deserialize, Serialize};

use crate::config::{SlaveKind, SlaveSpec};
use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};

/// Required prefix for every dynamic slave id.
pub const ID_PREFIX: &str = "lab_";
/// Maximum id length.
pub const MAX_ID_LEN: usize = 64;
/// Maximum conditions in one rule strategy.
pub const MAX_RULES: usize = 12;
/// Maximum Pine source length.
pub const MAX_SOURCE_LEN: usize = 8_000;
/// Longest lookback an indicator may request.
const MAX_PERIOD: usize = 400;
/// Completed candles a Pine script needs before it is worth running.
const MIN_PINE_BARS: usize = 30;
/// Conviction used when a script records an entry but plots no strength.
const DEFAULT_PINE_STRENGTH: f64 = 0.6;

fn default_kind() -> String {
    "rules".to_string()
}

fn default_true() -> bool {
    true
}

fn default_strength() -> f64 {
    0.5
}

/// One stored, runtime-registered strategy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicSlaveSpec {
    /// Stable slave id; must start with ID_PREFIX.
    pub id: String,
    /// Human label.
    #[serde(default)]
    pub name: String,
    /// 'rules' or 'pine'.
    #[serde(default = "default_kind")]
    pub kind: String,
    /// Pine source when kind is 'pine'.
    #[serde(default)]
    pub source: Option<String>,
    /// Rule set when kind is 'rules': {"rules": [ ... ]}.
    #[serde(default)]
    pub params: serde_json::Value,
    /// Timeframes to evaluate; empty means every ladder frame (rules) or the
    /// finest frame (pine).
    #[serde(default)]
    pub timeframes: Vec<String>,
    /// Whether the strategy may vote in fusion.
    #[serde(default = "default_true")]
    pub vote_eligible: bool,
}

/// One condition in a rule strategy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleCondition {
    /// 'momentum', 'rsi', 'ema_trend', 'range_position' or 'atr'.
    pub indicator: String,
    /// Lookback in bars.
    #[serde(default)]
    pub period: Option<usize>,
    /// Fast EMA length (ema_trend only).
    #[serde(default)]
    pub fast: Option<usize>,
    /// Slow EMA length (ema_trend only).
    #[serde(default)]
    pub slow: Option<usize>,
    /// 'lt', 'gt', 'le' or 'ge'.
    pub op: String,
    /// Threshold the indicator value is compared against.
    pub value: f64,
    /// 'bullish' or 'bearish'.
    pub bias: String,
    /// Evidence strength contributed when the condition holds, 0..1.
    #[serde(default = "default_strength")]
    pub strength: f64,
    /// Restrict this condition to one timeframe label.
    #[serde(default)]
    pub timeframe: Option<String>,
}

/// Reject a spec that could never run safely.
///
/// # Errors
/// A human-readable reason when the id, kind, source or rule set is invalid.
pub fn validate_spec(spec: &DynamicSlaveSpec) -> Result<(), String> {
    let id = spec.id.trim();
    if !id.starts_with(ID_PREFIX) {
        return Err(format!("dynamic slave id must start with {ID_PREFIX}"));
    }
    if id.len() > MAX_ID_LEN {
        return Err(format!(
            "dynamic slave id is longer than {MAX_ID_LEN} characters"
        ));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err("dynamic slave id may only contain a-z, 0-9 and _".to_string());
    }
    if spec.timeframes.iter().any(|tf| tf.trim().is_empty()) {
        return Err("timeframes may not contain empty entries".to_string());
    }
    match spec.kind.trim() {
        "rules" => {
            for rule in parse_rules(&spec.params)? {
                validate_rule(&rule)?;
            }
            Ok(())
        }
        "pine" => {
            let source = spec.source.clone().unwrap_or_default();
            if source.trim().is_empty() {
                return Err("a pine strategy needs source text".to_string());
            }
            if source.len() > MAX_SOURCE_LEN {
                return Err(format!(
                    "pine source is longer than {MAX_SOURCE_LEN} characters"
                ));
            }
            match pine_lite::vet(&source) {
                Ok(_) => Ok(()),
                Err(errors) => Err(format!(
                    "pine source failed vetting with {} error(s)",
                    errors.len()
                )),
            }
        }
        other => Err(format!("unknown dynamic slave kind {other}")),
    }
}

fn validate_rule(rule: &RuleCondition) -> Result<(), String> {
    if !matches!(
        rule.indicator.as_str(),
        "momentum" | "rsi" | "ema_trend" | "range_position" | "atr"
    ) {
        return Err(format!("unknown indicator {}", rule.indicator));
    }
    if !matches!(rule.op.as_str(), "lt" | "gt" | "le" | "ge") {
        return Err(format!("unknown comparison {}", rule.op));
    }
    if !matches!(rule.bias.as_str(), "bullish" | "bearish") {
        return Err(format!("unknown bias {}", rule.bias));
    }
    if !rule.value.is_finite() {
        return Err("condition threshold must be a finite number".to_string());
    }
    if !rule.strength.is_finite() || rule.strength <= 0.0 || rule.strength > 1.0 {
        return Err("condition strength must be in (0, 1]".to_string());
    }
    for (name, value) in [
        ("period", rule.period),
        ("fast", rule.fast),
        ("slow", rule.slow),
    ] {
        if let Some(period) = value {
            if !(2..=MAX_PERIOD).contains(&period) {
                return Err(format!("{name} must be between 2 and {MAX_PERIOD}"));
            }
        }
    }
    if rule.indicator == "ema_trend" {
        let fast = rule.fast.unwrap_or(9);
        let slow = rule.slow.unwrap_or(21);
        if fast >= slow {
            return Err("ema_trend needs fast < slow".to_string());
        }
    }
    if let Some(timeframe) = &rule.timeframe {
        if timeframe.trim().is_empty() {
            return Err("condition timeframe may not be empty".to_string());
        }
    }
    Ok(())
}

/// Parse params.rules.
///
/// # Errors
/// When the params do not hold a usable rule array.
pub fn parse_rules(params: &serde_json::Value) -> Result<Vec<RuleCondition>, String> {
    let rules = params
        .get("rules")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "params.rules must be an array".to_string())?;
    if rules.is_empty() {
        return Err("a rule strategy needs at least one condition".to_string());
    }
    if rules.len() > MAX_RULES {
        return Err(format!(
            "a rule strategy may hold at most {MAX_RULES} conditions"
        ));
    }
    rules
        .iter()
        .map(|raw| {
            serde_json::from_value::<RuleCondition>(raw.clone())
                .map_err(|error| format!("invalid condition: {error}"))
        })
        .collect()
}

/// The config spec a dynamic slave contributes to a bot's slave list.
#[must_use]
pub fn slave_spec(spec: &DynamicSlaveSpec) -> SlaveSpec {
    SlaveSpec {
        id: spec.id.clone(),
        kind: SlaveKind::Model,
        enabled: true,
        vote_eligible: spec.vote_eligible,
        timeout_ms: 10_000,
    }
}

/// Build runnable slaves from stored specs, silently skipping invalid ones.
///
/// Validation happens before persistence, so a skipped spec here means the row
/// was written by an older build or edited by hand.
#[must_use]
pub fn from_specs(specs: &[DynamicSlaveSpec]) -> Vec<Box<dyn Slave>> {
    specs
        .iter()
        .filter(|spec| validate_spec(spec).is_ok())
        .map(|spec| Box::new(DynamicSlave::new(spec.clone())) as Box<dyn Slave>)
        .collect()
}

/// Intern a runtime id as a static string.
///
/// The Slave trait requires a static id. Leaking one short string per unique id
/// is bounded by the number of strategies ever deployed, so this is a
/// deliberate trade rather than a per-run leak.
fn intern_id(id: &str) -> &'static str {
    static CACHE: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = guard.get(id) {
        return existing;
    }
    let leaked: &'static str = Box::leak(id.to_string().into_boxed_str());
    guard.insert(id.to_string(), leaked);
    leaked
}

/// A strategy loaded from data.
pub struct DynamicSlave {
    id: &'static str,
    spec: DynamicSlaveSpec,
    rules: Vec<RuleCondition>,
    script: Option<pine_lite::parse::Script>,
}

impl DynamicSlave {
    fn new(spec: DynamicSlaveSpec) -> Self {
        let id = intern_id(&spec.id);
        let rules = if spec.kind == "rules" {
            parse_rules(&spec.params).unwrap_or_default()
        } else {
            Vec::new()
        };
        let script = if spec.kind == "pine" {
            spec.source
                .as_deref()
                .and_then(|source| pine_lite::vet(source).ok().map(|(_, script)| script))
        } else {
            None
        };
        Self {
            id,
            spec,
            rules,
            script,
        }
    }

    fn unavailable(&self, ctx: &SlaveContext<'_>, reason: impl Into<String>) -> SlaveReport {
        SlaveReport::unavailable(
            self.id,
            ctx.symbol,
            ctx.as_of_ns,
            ctx.ladder.clone(),
            reason,
        )
    }

    fn analyze_rules(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        if self.rules.is_empty() {
            return self.unavailable(ctx, "strategy has no usable conditions");
        }
        let mut per_frame = Vec::new();
        let mut evaluated = 0usize;
        let mut triggered = 0usize;
        let mut bull_total = 0.0f64;
        let mut bear_total = 0.0f64;

        for frame in &ctx.observation.frames {
            let label = frame.timeframe.to_string();
            if !self.spec.timeframes.is_empty()
                && !self.spec.timeframes.iter().any(|tf| tf == &label)
            {
                continue;
            }
            let mut bull = 0.0f64;
            let mut bear = 0.0f64;
            let mut notes = Vec::new();
            let mut metrics = serde_json::Map::new();
            let mut frame_evaluated = 0usize;
            for rule in &self.rules {
                if let Some(timeframe) = &rule.timeframe {
                    if timeframe != &label {
                        continue;
                    }
                }
                let Some(value) = indicator_value(rule, &frame.candles) else {
                    continue;
                };
                frame_evaluated += 1;
                let key = format!("{}_{}", rule.indicator, frame_evaluated);
                metrics.insert(key, serde_json::json!(round(value, 4)));
                if !compare(value, &rule.op, rule.value) {
                    continue;
                }
                let strength = rule.strength.clamp(0.0, 1.0);
                if rule.bias == "bullish" {
                    bull += strength;
                } else {
                    bear += strength;
                }
                notes.push(format!(
                    "{} {} {:.3} (measured {:.3}) => {}",
                    rule.indicator, rule.op, rule.value, value, rule.bias
                ));
            }
            if frame_evaluated == 0 {
                continue;
            }
            evaluated += frame_evaluated;
            triggered += notes.len();
            bull_total += bull;
            bear_total += bear;
            let (bias, strength) = if bull > bear {
                (SlaveDirection::Bullish, bull)
            } else if bear > bull {
                (SlaveDirection::Bearish, bear)
            } else {
                (SlaveDirection::Neutral, 0.0)
            };
            per_frame.push(FrameFinding {
                timeframe: label,
                bias,
                strength: strength.clamp(0.0, 1.0),
                notes,
                metrics: serde_json::Value::Object(metrics),
            });
        }

        if per_frame.is_empty() {
            return self.unavailable(ctx, "no frame had enough completed candles");
        }
        if triggered == 0 {
            // No opinion must not count as a vote: an all-neutral report would
            // still pad the voting quorum.
            return self.unavailable(ctx, "no condition triggered on any frame");
        }

        let (direction, total) = if bull_total > bear_total {
            (SlaveDirection::Bullish, bull_total)
        } else if bear_total > bull_total {
            (SlaveDirection::Bearish, bear_total)
        } else {
            (SlaveDirection::Neutral, 0.0)
        };
        let frames = per_frame.len() as f64;
        let coverage = triggered as f64 / evaluated.max(1) as f64;
        SlaveReport {
            slave_id: self.id.to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength: (total / frames).clamp(0.0, 1.0),
            confidence: (0.5 + 0.5 * coverage).clamp(0.0, 1.0),
            vote_eligible: self.spec.vote_eligible,
            veto: false,
            per_frame,
            cross_frame: serde_json::Value::Null,
            setup: None,
            data_quality: serde_json::json!({"ok": true, "conditions_evaluated": evaluated}),
            limitations: Vec::new(),
            evidence: Vec::new(),
        }
    }

    fn analyze_pine(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let Some(script) = self.script.as_ref() else {
            return self.unavailable(ctx, "pine source was not vetted");
        };
        let frame = {
            let frames = &ctx.observation.frames;
            if self.spec.timeframes.is_empty() {
                frames.iter().min_by_key(|frame| frame.timeframe.nanos())
            } else {
                frames.iter().find(|frame| {
                    self.spec
                        .timeframes
                        .iter()
                        .any(|tf| *tf == frame.timeframe.to_string())
                })
            }
        };
        let Some(frame) = frame else {
            return self.unavailable(ctx, "no frame matched this strategy's timeframes");
        };
        if frame.candles.len() < MIN_PINE_BARS {
            return self.unavailable(
                ctx,
                format!("pine needs at least {MIN_PINE_BARS} completed candles"),
            );
        }
        let output = match pine_lite::interp::run(script, &frame.candles, &pine_lite::Inputs::default())
        {
            Ok(output) => output,
            Err(error) => return self.unavailable(ctx, format!("pine run failed: {error}")),
        };

        let last = frame.candles.len() - 1;
        let mut bull = false;
        let mut bear = false;
        let mut notes = Vec::new();
        for (bar, intent) in &output.intents {
            if *bar != last {
                continue;
            }
            match intent {
                pine_lite::interp::Intent::Entry { id, long, .. } => {
                    if *long {
                        bull = true;
                    } else {
                        bear = true;
                    }
                    notes.push(format!(
                        "entry {id} {}",
                        if *long { "long" } else { "short" }
                    ));
                }
                pine_lite::interp::Intent::Close { .. } => notes.push("close".to_string()),
                pine_lite::interp::Intent::Exit { .. } => notes.push("exit bracket".to_string()),
                _ => {}
            }
        }
        if bull && bear {
            return self.unavailable(ctx, "script recorded conflicting entry intents");
        }
        if !bull && !bear {
            return self.unavailable(ctx, "script recorded no entry intent on the last bar");
        }

        let strength = output
            .plots
            .iter()
            .find(|plot| plot.title.eq_ignore_ascii_case("strength"))
            .and_then(|plot| plot.values.last().copied())
            .filter(|value| value.is_finite())
            .map_or(DEFAULT_PINE_STRENGTH, |value| value.clamp(0.0, 1.0));
        let direction = if bull {
            SlaveDirection::Bullish
        } else {
            SlaveDirection::Bearish
        };
        SlaveReport {
            slave_id: self.id.to_string(),
            symbol: ctx.symbol.to_string(),
            as_of_ns: ctx.as_of_ns,
            ladder: ctx.ladder.clone(),
            direction,
            strength,
            confidence: 0.6,
            vote_eligible: self.spec.vote_eligible,
            veto: false,
            per_frame: vec![FrameFinding {
                timeframe: frame.timeframe.to_string(),
                bias: direction,
                strength,
                notes,
                metrics: serde_json::json!({"bars": frame.candles.len()}),
            }],
            cross_frame: serde_json::Value::Null,
            setup: None,
            data_quality: serde_json::json!({"ok": true, "kind": "pine"}),
            limitations: vec!["direction read from the last bar's entry intents".to_string()],
            evidence: Vec::new(),
        }
    }
}

impl Slave for DynamicSlave {
    fn id(&self) -> &'static str {
        self.id
    }

    fn vote_eligible(&self) -> bool {
        self.spec.vote_eligible
    }

    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        match self.spec.kind.as_str() {
            "rules" => self.analyze_rules(ctx),
            "pine" => self.analyze_pine(ctx),
            other => self.unavailable(ctx, format!("dynamic slave kind {other} is not enabled")),
        }
    }
}

fn indicator_value(rule: &RuleCondition, candles: &[Candle]) -> Option<f64> {
    let closes: Vec<f64> = candles
        .iter()
        .map(|candle| candle.close)
        .filter(|close| close.is_finite() && *close > 0.0)
        .collect();
    match rule.indicator.as_str() {
        "momentum" => momentum_pct(&closes, rule.period.unwrap_or(10)),
        "rsi" => rsi(&closes, rule.period.unwrap_or(14)),
        "ema_trend" => ema_trend_pct(&closes, rule.fast.unwrap_or(9), rule.slow.unwrap_or(21)),
        "range_position" => range_position_pct(candles, rule.period.unwrap_or(20)),
        "atr" => atr_pct(candles, rule.period.unwrap_or(14)),
        _ => None,
    }
}

/// Percent change between the last close and the close 'period' bars earlier.
fn momentum_pct(closes: &[f64], period: usize) -> Option<f64> {
    if period < 1 || closes.len() <= period {
        return None;
    }
    let last = *closes.last()?;
    let base = closes[closes.len() - 1 - period];
    if base <= 0.0 {
        return None;
    }
    Some((last - base) / base * 100.0)
}

/// Simple window RSI (not Wilder-smoothed): deterministic and cheap.
fn rsi(closes: &[f64], period: usize) -> Option<f64> {
    if period < 2 || closes.len() <= period {
        return None;
    }
    let start = closes.len() - period;
    let mut gains = 0.0f64;
    let mut losses = 0.0f64;
    for index in start..closes.len() {
        let delta = closes[index] - closes[index - 1];
        if delta >= 0.0 {
            gains += delta;
        } else {
            losses -= delta;
        }
    }
    let average_gain = gains / period as f64;
    let average_loss = losses / period as f64;
    if average_loss <= 0.0 {
        return Some(100.0);
    }
    let rs = average_gain / average_loss;
    Some(100.0 - 100.0 / (1.0 + rs))
}

fn ema(values: &[f64], period: usize) -> Option<f64> {
    if period < 1 || values.len() < period {
        return None;
    }
    let k = 2.0 / (period as f64 + 1.0);
    let mut current = values[..period].iter().sum::<f64>() / period as f64;
    for value in &values[period..] {
        current = value * k + current * (1.0 - k);
    }
    Some(current)
}

/// Percent gap between a fast and a slow EMA of the closes.
fn ema_trend_pct(closes: &[f64], fast: usize, slow: usize) -> Option<f64> {
    if fast >= slow {
        return None;
    }
    let fast_ema = ema(closes, fast)?;
    let slow_ema = ema(closes, slow)?;
    if slow_ema <= 0.0 {
        return None;
    }
    Some((fast_ema - slow_ema) / slow_ema * 100.0)
}

/// Where the last close sits inside the window's high/low range, 0..100.
fn range_position_pct(candles: &[Candle], period: usize) -> Option<f64> {
    if period < 2 || candles.len() < period {
        return None;
    }
    let window = &candles[candles.len() - period..];
    let high = window
        .iter()
        .map(|candle| candle.high)
        .fold(f64::MIN, f64::max);
    let low = window
        .iter()
        .map(|candle| candle.low)
        .fold(f64::MAX, f64::min);
    let last = window.last()?.close;
    if !(high > low) {
        return None;
    }
    Some((last - low) / (high - low) * 100.0)
}

/// Average true range over the window, as a percent of the last close.
fn atr_pct(candles: &[Candle], period: usize) -> Option<f64> {
    if period < 2 || candles.len() <= period {
        return None;
    }
    let start = candles.len() - period;
    let mut sum = 0.0f64;
    for index in start..candles.len() {
        let candle = &candles[index];
        let true_range = if index == 0 {
            candle.high - candle.low
        } else {
            let previous_close = candles[index - 1].close;
            (candle.high - candle.low)
                .max((candle.high - previous_close).abs())
                .max((candle.low - previous_close).abs())
        };
        sum += true_range;
    }
    let last = candles.last()?.close;
    if last <= 0.0 {
        return None;
    }
    Some(sum / period as f64 / last * 100.0)
}

fn compare(value: f64, op: &str, threshold: f64) -> bool {
    match op {
        "lt" => value < threshold,
        "gt" => value > threshold,
        "le" => value <= threshold,
        "ge" => value >= threshold,
        _ => false,
    }
}

fn round(value: f64, decimals: u32) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let factor = 10f64.powi(i32::try_from(decimals).unwrap_or(0));
    (value * factor).round() / factor
}

#[cfg(test)]
mod tests {
    use super::*;
    use analytics_core::multiscale::MultiTimeframeObservation;
    use analytics_core::types::Timeframe;

    const ALWAYS_LONG: &str = concat!(
        "//@pine_lite version=1 overlay=false title=\"Lab always long\" ",
        "strategy(initial_capital=10000, default_qty_type=\"percent_of_equity\", default_qty_value=10, commission_value=0)\n",
        "if close > 0\n",
        "    strategy.entry(\"long\", direction=\"long\")\n",
    );

    fn candles(count: usize, start: f64, step: f64) -> Vec<Candle> {
        (0..count)
            .map(|i| {
                let close = start + step * i as f64;
                Candle {
                    symbol: "BTCUSDT".to_string(),
                    timeframe: Timeframe::M15,
                    open_time: i as i64 * 900_000_000_000,
                    open: close - step / 2.0,
                    high: close + 0.5,
                    low: close - 0.5,
                    close,
                    volume: 1.0,
                    buy_volume: 0.6,
                    sell_volume: 0.4,
                }
            })
            .collect()
    }

    fn spec_with_rules(rules: serde_json::Value) -> DynamicSlaveSpec {
        DynamicSlaveSpec {
            id: "lab_momentum_test".to_string(),
            name: "momentum test".to_string(),
            kind: "rules".to_string(),
            source: None,
            params: serde_json::json!({ "rules": rules }),
            timeframes: Vec::new(),
            vote_eligible: true,
        }
    }

    fn pine_spec(source: &str) -> DynamicSlaveSpec {
        DynamicSlaveSpec {
            id: "lab_pine_test".to_string(),
            name: "pine test".to_string(),
            kind: "pine".to_string(),
            source: Some(source.to_string()),
            params: serde_json::Value::Null,
            timeframes: Vec::new(),
            vote_eligible: true,
        }
    }

    fn run(slave: &DynamicSlave, series: &[(Timeframe, Vec<Candle>)]) -> SlaveReport {
        let as_of_ns = (series[0].1.len() as i64 + 1) * 900_000_000_000;
        let observation = MultiTimeframeObservation::from_series(
            "BTCUSDT",
            as_of_ns,
            series.to_vec(),
            "test",
            2,
        )
        .expect("observation builds");
        let ctx = SlaveContext {
            symbol: "BTCUSDT",
            as_of_ns,
            ladder: vec!["15m".to_string()],
            observation: &observation,
            series,
            trades_by_timeframe: &[],
            econ_events: &[],
            research: None,
        };
        slave.analyze(&ctx)
    }

    #[test]
    fn ids_must_be_namespaced_and_clean() {
        let mut spec = spec_with_rules(serde_json::json!([{
            "indicator": "momentum", "period": 5, "op": "gt", "value": 1.0, "bias": "bullish"
        }]));
        assert!(validate_spec(&spec).is_ok());
        for bad in ["structure", "lab", "LAB_x", "lab-x", "lab_X"] {
            spec.id = bad.to_string();
            assert!(validate_spec(&spec).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn unknown_indicator_and_comparison_are_rejected() {
        let bad_indicator = spec_with_rules(serde_json::json!([{
            "indicator": "moon_phase", "op": "gt", "value": 1.0, "bias": "bullish"
        }]));
        assert!(validate_spec(&bad_indicator).is_err());
        let bad_op = spec_with_rules(serde_json::json!([{
            "indicator": "rsi", "op": "approx", "value": 30.0, "bias": "bullish"
        }]));
        assert!(validate_spec(&bad_op).is_err());
        assert!(validate_spec(&spec_with_rules(serde_json::json!([]))).is_err());
    }

    #[test]
    fn pine_source_must_vet() {
        assert!(validate_spec(&pine_spec(ALWAYS_LONG)).is_ok());
        assert!(validate_spec(&pine_spec("this is not pine at all")).is_err());
    }

    #[test]
    fn an_uptrend_triggers_a_bullish_momentum_rule() {
        let series = vec![(Timeframe::M15, candles(40, 100.0, 1.0))];
        let slave = DynamicSlave::new(spec_with_rules(serde_json::json!([{
            "indicator": "momentum", "period": 5, "op": "gt", "value": 1.0,
            "bias": "bullish", "strength": 0.7
        }])));
        let report = run(&slave, &series);
        assert_eq!(report.direction, SlaveDirection::Bullish);
        assert!(report.vote_eligible);
        assert_eq!(report.per_frame.len(), 1);
        assert_eq!(report.per_frame[0].timeframe, "15m");
        assert!(report.strength > 0.0);
    }

    #[test]
    fn a_downtrend_triggers_a_bearish_rule() {
        let series = vec![(Timeframe::M15, candles(40, 200.0, -1.0))];
        let slave = DynamicSlave::new(spec_with_rules(serde_json::json!([{
            "indicator": "momentum", "period": 5, "op": "lt", "value": -1.0,
            "bias": "bearish", "strength": 0.6
        }])));
        assert_eq!(run(&slave, &series).direction, SlaveDirection::Bearish);
    }

    #[test]
    fn no_triggered_condition_reports_unavailable_not_neutral() {
        let series = vec![(Timeframe::M15, candles(40, 100.0, 0.0))];
        let slave = DynamicSlave::new(spec_with_rules(serde_json::json!([{
            "indicator": "momentum", "period": 5, "op": "gt", "value": 50.0, "bias": "bullish"
        }])));
        let report = run(&slave, &series);
        assert_eq!(report.direction, SlaveDirection::Unknown);
        assert!(!report.vote_eligible);
    }

    #[test]
    fn short_history_reports_unavailable() {
        let series = vec![(Timeframe::M15, candles(4, 100.0, 1.0))];
        let slave = DynamicSlave::new(spec_with_rules(serde_json::json!([{
            "indicator": "rsi", "period": 50, "op": "lt", "value": 30.0, "bias": "bullish"
        }])));
        let report = run(&slave, &series);
        assert_eq!(report.direction, SlaveDirection::Unknown);
        assert!(!report.vote_eligible);
    }

    #[test]
    fn a_pine_entry_intent_becomes_a_vote() {
        let series = vec![(Timeframe::M15, candles(60, 100.0, 0.5))];
        let slave = DynamicSlave::new(pine_spec(ALWAYS_LONG));
        let report = run(&slave, &series);
        assert_eq!(report.direction, SlaveDirection::Bullish);
        assert!(report.vote_eligible);
        assert!(report.strength > 0.0);
    }

    #[test]
    fn a_pine_script_without_a_last_bar_entry_does_not_vote() {
        let series = vec![(Timeframe::M15, candles(60, 100.0, 0.5))];
        let never = concat!(
            "//@pine_lite version=1 overlay=false title=\"Lab never\" ",
            "strategy(initial_capital=10000, default_qty_type=\"percent_of_equity\", default_qty_value=10, commission_value=0)\n",
            "if close < 0\n",
            "    strategy.entry(\"long\", direction=\"long\")\n",
        );
        let slave = DynamicSlave::new(pine_spec(never));
        let report = run(&slave, &series);
        assert_eq!(report.direction, SlaveDirection::Unknown);
        assert!(!report.vote_eligible);
    }

    #[test]
    fn from_specs_skips_invalid_rows() {
        let good = spec_with_rules(serde_json::json!([{
            "indicator": "rsi", "period": 14, "op": "lt", "value": 30.0, "bias": "bullish"
        }]));
        let mut bad = good.clone();
        bad.id = "structure".to_string();
        let slaves = from_specs(&[good, bad]);
        assert_eq!(slaves.len(), 1);
        assert_eq!(slaves[0].id(), "lab_momentum_test");
    }

    #[test]
    fn vote_eligible_flag_is_honoured() {
        let mut spec = spec_with_rules(serde_json::json!([{
            "indicator": "rsi", "period": 14, "op": "lt", "value": 30.0, "bias": "bullish"
        }]));
        spec.vote_eligible = false;
        let slave = DynamicSlave::new(spec.clone());
        assert!(!slave.vote_eligible());
        assert!(!slave_spec(&spec).vote_eligible);
    }

    #[test]
    fn interned_ids_are_stable() {
        let first = intern_id("lab_intern_check");
        let second = intern_id("lab_intern_check");
        assert!(std::ptr::eq(first, second));
    }
}
