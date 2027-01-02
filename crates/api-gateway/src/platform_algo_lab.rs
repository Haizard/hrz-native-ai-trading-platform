//! LLM strategy lab for the platform algo bot.
//!
//! The lab closes the loop the operator asked for: the loop model invents a
//! strategy idea, the platform researches it with its own web search, the
//! model turns idea plus research into a machine-checkable spec (a rule set or
//! a Pine-lite script), the deterministic backtester decides on a
//! chronological holdout whether it has an edge, and only a survivor is
//! deployed to the platform algo bot as a runtime-registered slave.
//!
//! Nothing here can place an order, change a risk limit or bypass a gate: the
//! model proposes, platform-algo validates, backtests and enforces. A live bot
//! is never auto-deployed unless PLATFORM_ALGO_LAB_AUTO_APPLY_LIVE=true and
//! every live gate passes.

use std::collections::HashMap;
use std::sync::Arc;

use ai_agent::web_search::WebSearcher;
use analytics_core::types::{Candle, Timeframe};
use axum::extract::{Path, State};
use axum::Json;
use platform_algo::adapters::dynamic::{self, DynamicSlaveSpec};
use platform_algo::backtest::run_backtest_with_slaves;
use platform_algo::{
    BacktestExecutionConfig, BacktestObjective, BacktestReport, BacktestRequest, HedgeRule,
    PaperExecutionConfig, StrategyCandidate,
};
use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::extract::ApiQuery;
use crate::platform_algo_llm::LoopLlmConfig;
use crate::platform_algo_routes::{
    apply_stored_execution, config_from_row, ensure_promotion_allowed, exec_config_from_env,
    load_backtest_series, notify_platform_algo_telegram, require_db, resolve_backtest_ladder,
    resolve_backtest_symbols, resolve_bot, symbols_from_json, timeframe_label, web_search_snippets,
    PlatformAdmin,
};
use crate::AppState;

/// Candle series per symbol, in the shape the backtester expects.
type SeriesMap = HashMap<String, Vec<(Timeframe, Vec<Candle>)>>;

const IDEA_SYSTEM: &str = r#"You are the strategy inventor inside a systematic trading research lab.
Propose a small number of genuinely different, testable strategy ideas for a crypto
futures bot. Each idea must be expressible either as a rule set over
momentum/rsi/ema_trend/range_position/atr indicators, or as a short Pine-lite script.
Never claim profitability and never propose changes to risk limits, position sizing
or the kill switch.
Answer with one JSON object and nothing else:
{"ideas":[{"slug":"lab_snake_case_id","name":"short label","thesis":"one or two sentences",
"search_queries":["web search query"],"hedge":{"enabled":true,"trigger_pct":0.6,"ratio":0.5,
"stop_pct":1.0,"target_pct":1.5}}]}"#;

const SPEC_SYSTEM: &str = r#"You write machine-checkable strategy specs for a trading research lab.
Answer with one JSON object and nothing else:
{"spec":{...},"hedge":{"enabled":false,"trigger_pct":0.6,"ratio":0.5,"stop_pct":1.0,"target_pct":1.5}}

spec.id must start with "lab_", use only a-z, 0-9 and _, and be at most 64 characters.
spec.name is a short human label. spec.vote_eligible is a boolean.
spec.timeframes is an array of timeframe labels taken from the ladder you are given.

Kind "rules": spec.params = {"rules":[...]} holding 1 to 12 conditions. Each condition:
{"indicator":"momentum|rsi|ema_trend|range_position|atr","period":int,"fast":int,"slow":int,
"op":"lt|gt|le|ge","value":number,"bias":"bullish|bearish","strength":0.0-1.0,"timeframe":"optional label"}
momentum is the percent change over period bars. rsi is the classic RSI over period bars
(0-100). ema_trend is (fast EMA - slow EMA) / slow EMA in percent and needs fast < slow.
range_position is where close sits inside the period-bar range (0-100). atr is the average
true range over period bars in price units. A condition contributes evidence only when its
comparison holds.

Kind "pine": spec.source is a Pine-lite script. The first line must be exactly
//@pine_lite version=1 overlay=false title="Name"
followed by plain statements, for example:
fast = ta.ema(close, 9)
slow = ta.ema(close, 21)
if fast > slow
    strategy.entry("long", direction="long")
if fast < slow
    strategy.entry("short", direction="short")
strength = fast > slow ? 0.7 : 0.3
plot(strength, title="strength")
Direction is read only from the entry intents recorded on the most recent bar, so write the
entry condition as a state (fast > slow) and not as a one-off event such as ta.crossover:
a script that fires only on a rare crossover usually has no opinion and never votes.
Use strategy.entry("short", direction="short") for a short. The script must plot a series
titled "strength" between 0 and 1. Indent if-bodies with four spaces. Never use semicolons.

The hedge object is optional. When enabled, the executor opens one opposite-side hedge leg
once the primary position is at least trigger_pct under water, sized at ratio of the primary
notional, with its own stop_pct and target_pct."#;

/// Env-driven lab configuration.
#[derive(Debug, Clone)]
pub struct LabConfig {
    /// Ideas invented per cycle.
    pub max_ideas: usize,
    /// Minimum closed trades on the holdout split.
    pub min_holdout_trades: u64,
    /// Minimum net return percent on the holdout split (exclusive).
    pub min_holdout_return_pct: f64,
    /// Maximum drawdown percent on the holdout split.
    pub max_holdout_drawdown_pct: f64,
    /// Minimum net return percent over the combined period (exclusive).
    pub min_combined_return_pct: f64,
    /// Deploy a survivor to a paper bot without an operator click.
    pub auto_apply_paper: bool,
    /// Deploy a survivor to a live bot (still gated by the live arm and gates).
    pub auto_apply_live: bool,
    /// Research every idea with the platform web search.
    pub search: bool,
    /// Candles per frame loaded for the backtest.
    pub lookback_bars: usize,
    /// Chronological train fraction.
    pub train_fraction: f64,
    /// Minimum completed candles per frame.
    pub min_completed_candles: usize,
}

impl LabConfig {
    /// Read the lab configuration from the environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            max_ideas: env_usize("PLATFORM_ALGO_LAB_MAX_IDEAS", 2).clamp(1, 6),
            min_holdout_trades: env_u64("PLATFORM_ALGO_LAB_MIN_HOLDOUT_TRADES", 10).max(1),
            min_holdout_return_pct: env_f64("PLATFORM_ALGO_LAB_MIN_HOLDOUT_RETURN_PCT", 0.0),
            max_holdout_drawdown_pct: env_f64("PLATFORM_ALGO_LAB_MAX_HOLDOUT_DRAWDOWN_PCT", 20.0)
                .max(0.5),
            min_combined_return_pct: env_f64("PLATFORM_ALGO_LAB_MIN_COMBINED_RETURN_PCT", 0.0),
            auto_apply_paper: env_bool("PLATFORM_ALGO_LAB_AUTO_APPLY_PAPER", true),
            auto_apply_live: env_bool("PLATFORM_ALGO_LAB_AUTO_APPLY_LIVE", false),
            search: env_bool("PLATFORM_ALGO_LAB_SEARCH", true),
            lookback_bars: env_usize("PLATFORM_ALGO_LAB_LOOKBACK_BARS", 400).clamp(120, 2000),
            train_fraction: env_f64("PLATFORM_ALGO_LAB_TRAIN_FRACTION", 0.7).clamp(0.1, 0.9),
            min_completed_candles: env_usize("PLATFORM_ALGO_LAB_MIN_COMPLETED_CANDLES", 30)
                .clamp(5, 500),
        }
    }
}

fn env_f64(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(default)
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(default)
}

fn env_bool(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        ),
        Err(_) => default,
    }
}

/// One invented idea, as the model returns it.
#[derive(Debug, Clone, Deserialize)]
struct Idea {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    thesis: String,
    #[serde(default)]
    search_queries: Vec<String>,
    #[serde(default)]
    hedge: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct IdeaBatch {
    #[serde(default)]
    ideas: Vec<Idea>,
}

#[derive(Debug, Clone, Deserialize)]
struct Synthesis {
    spec: serde_json::Value,
    #[serde(default)]
    hedge: Option<serde_json::Value>,
}

/// What one idea went through in a cycle.
#[derive(Debug, Clone, Serialize)]
pub struct LabIdeaOutcome {
    /// Slave id the strategy would run under.
    pub slug: String,
    /// Human label.
    pub name: String,
    /// rules or pine.
    pub kind: String,
    /// promoted, candidate or rejected.
    pub status: String,
    /// Why the idea ended in this status.
    pub reason: String,
    /// Web search queries used.
    pub research_queries: Vec<String>,
    /// How many research snippets were fed back to the model.
    pub research_hits: usize,
    /// Hedge rule the candidate was backtested with.
    pub hedge: HedgeRule,
    /// Backtest evidence: the lab candidate, the baseline and the reasons.
    pub backtest: Option<serde_json::Value>,
    /// Whether the strategy was deployed to the bot.
    pub deployed: bool,
}

impl LabIdeaOutcome {
    fn pending(idea: &Idea) -> Self {
        Self {
            slug: idea.slug.clone(),
            name: idea.name.clone(),
            kind: String::new(),
            status: "rejected".to_string(),
            reason: String::new(),
            research_queries: Vec::new(),
            research_hits: 0,
            hedge: HedgeRule::default(),
            backtest: None,
            deployed: false,
        }
    }

    fn rejected(mut self, reason: impl Into<String>) -> Self {
        self.status = "rejected".to_string();
        self.reason = reason.into();
        self
    }
}

/// Request body for one lab cycle.
#[derive(Debug, Deserialize)]
pub struct LabRunRequest {
    /// Bot id; resolved by venue when omitted.
    pub bot_id: Option<uuid::Uuid>,
    /// Venue fallback when no bot id is given.
    pub venue: Option<String>,
    /// Ideas to invent this cycle.
    pub max_ideas: Option<usize>,
}

/// Query for the stored lab strategies.
#[derive(Debug, Deserialize)]
pub struct LabListQuery {
    /// candidate, promoted, retired or rejected.
    pub status: Option<String>,
}

/// Promoted lab strategies, ready to be built into runtime slaves.
///
/// Invalid rows are skipped rather than failing the run: a strategy that no
/// longer validates must never take the bot down.
pub async fn promoted_specs(database: &db::Database) -> Vec<DynamicSlaveSpec> {
    let rows = match db::platform_algo_lab::list(database.pool(), Some("promoted")).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "lab slaves could not be loaded");
            return Vec::new();
        }
    };
    rows.iter()
        .filter_map(db::platform_algo_lab::to_dynamic_spec)
        .filter_map(|value| serde_json::from_value::<DynamicSlaveSpec>(value).ok())
        .filter(|spec| dynamic::validate_spec(spec).is_ok())
        .collect()
}

/// Run one full lab cycle: invent, research, backtest, deploy.
///
/// # Errors
/// When the database, the bot or the loop model is unavailable, or when the
/// model cannot produce a usable idea list.
pub async fn run_cycle(
    state: &AppState,
    bot_id: Option<uuid::Uuid>,
    venue: Option<&str>,
    max_ideas: Option<usize>,
) -> Result<serde_json::Value, ApiError> {
    let database = require_db(state)?;
    let bot = resolve_bot(&database, bot_id, venue).await?;
    let Some(llm) = LoopLlmConfig::from_env() else {
        return Err(ApiError::bad_request(
            "LLM_NOT_CONFIGURED",
            "the strategy lab needs the loop model: set PLATFORM_ALGO_LLM_ENABLED=true with a provider, model and key",
        ));
    };
    let cfg = LabConfig::from_env();
    let symbols = resolve_backtest_symbols(&bot, None)?;
    let ladder = resolve_backtest_ladder(&bot, None)?;
    let ladder_labels: Vec<String> = ladder
        .iter()
        .map(|tf| timeframe_label(*tf).to_string())
        .collect();
    let series = Arc::new(load_backtest_series(state, &symbols, &ladder, cfg.lookback_bars).await?);

    let ideas = propose_ideas(&llm, &cfg, &symbols, &ladder_labels).await?;
    let limit = max_ideas.unwrap_or(cfg.max_ideas).clamp(1, 6);
    let mut outcomes = Vec::new();
    for idea in ideas.into_iter().take(limit) {
        outcomes.push(
            evaluate_idea(
                state,
                &database,
                &bot,
                &llm,
                &cfg,
                &idea,
                &symbols,
                &ladder_labels,
                &series,
            )
            .await,
        );
    }

    Ok(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "model": llm.label(),
        "symbols": symbols,
        "ladder": ladder_labels,
        "ideas": outcomes,
    }))
}

async fn propose_ideas(
    llm: &LoopLlmConfig,
    cfg: &LabConfig,
    symbols: &[String],
    ladder: &[String],
) -> Result<Vec<Idea>, ApiError> {
    let user = format!(
        "Invent {} strategy idea(s) for these symbols: {}. Available ladder timeframes: {}. \
         Make the ideas different from each other and usable on this ladder.",
        cfg.max_ideas,
        symbols.join(", "),
        ladder.join(", ")
    );
    let reply = llm
        .complete(IDEA_SYSTEM, &user, 900)
        .await
        .map_err(|error| ApiError::bad_request("LLM_CALL_FAILED", error))?;
    let value =
        extract_json(&reply).map_err(|error| ApiError::bad_request("LLM_BAD_REPLY", error))?;
    let batch: IdeaBatch = serde_json::from_value(value).map_err(|error| {
        ApiError::bad_request("LLM_BAD_REPLY", format!("idea list is not usable: {error}"))
    })?;
    if batch.ideas.is_empty() {
        return Err(ApiError::bad_request(
            "LLM_BAD_REPLY",
            "the model returned no ideas",
        ));
    }
    Ok(batch.ideas)
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_idea(
    state: &AppState,
    database: &db::Database,
    bot: &db::platform_algo::PlatformAlgoBotRow,
    llm: &LoopLlmConfig,
    cfg: &LabConfig,
    idea: &Idea,
    symbols: &[String],
    ladder_labels: &[String],
    series: &Arc<SeriesMap>,
) -> LabIdeaOutcome {
    let mut outcome = LabIdeaOutcome::pending(idea);

    let (queries, snippets) = research(state, idea, cfg).await;
    outcome.research_queries = queries.clone();
    outcome.research_hits = snippets.len();

    let synthesis = match synthesize(llm, idea, &snippets, ladder_labels).await {
        Ok(value) => value,
        Err(error) => {
            return outcome.rejected(format!("the model could not produce a spec: {error}"))
        }
    };

    let mut spec: DynamicSlaveSpec = match serde_json::from_value(synthesis.spec.clone()) {
        Ok(spec) => spec,
        Err(error) => {
            return outcome.rejected(format!("spec does not match the schema: {error}"))
        }
    };
    let base_slug = normalize_slug(&spec.id, &idea.slug);
    spec.id = match unique_slug(database, &base_slug).await {
        Ok(slug) => slug,
        Err(error) => return outcome.rejected(error),
    };
    if spec.name.trim().is_empty() {
        spec.name = if idea.name.trim().is_empty() {
            spec.id.clone()
        } else {
            idea.name.clone()
        };
    }
    if let Err(error) = dynamic::validate_spec(&spec) {
        return outcome.rejected(format!("spec rejected by the validator: {error}"));
    }
    outcome.slug = spec.id.clone();
    outcome.name = spec.name.clone();
    outcome.kind = spec.kind.clone();

    // Judge the candidate under the execution config the bot really runs with,
    // then swap in the hedge rule this idea proposes (if it proposed a usable one).
    let base_execution = execution_base(database, bot.id).await;
    let hedge = parse_hedge(synthesis.hedge.as_ref().or(idea.hedge.as_ref()))
        .unwrap_or(base_execution.hedge);
    outcome.hedge = hedge;

    let bot_cfg = config_from_row(bot, symbols_from_json(&bot.symbol_universe).unwrap_or_default());
    let capital = if bot.capital > 0.0 {
        bot.capital
    } else {
        bot_cfg.capital
    };
    let baseline_ids: Vec<String> = bot_cfg
        .slaves
        .iter()
        .filter(|spec| spec.enabled)
        .map(|spec| spec.id.clone())
        .collect();
    let mut lab_ids = baseline_ids.clone();
    if !lab_ids.contains(&spec.id) {
        lab_ids.push(spec.id.clone());
    }
    let baseline_request = BacktestRequest {
        symbols: symbols.to_vec(),
        ladder: ladder_labels.to_vec(),
        min_completed_candles: cfg.min_completed_candles,
        train_fraction: cfg.train_fraction,
        objective: BacktestObjective::EdgeScore,
        candidate: StrategyCandidate {
            name: "baseline".to_string(),
            slave_ids: baseline_ids,
            fusion: bot_cfg.fusion,
            execution: BacktestExecutionConfig {
                capital,
                execution: base_execution.clone(),
                risk: bot_cfg.risk.clone(),
            },
        },
    };
    let lab_execution = PaperExecutionConfig {
        hedge,
        ..base_execution
    };
    let lab_request = BacktestRequest {
        symbols: symbols.to_vec(),
        ladder: ladder_labels.to_vec(),
        min_completed_candles: cfg.min_completed_candles,
        train_fraction: cfg.train_fraction,
        objective: BacktestObjective::EdgeScore,
        candidate: StrategyCandidate {
            name: format!("lab:{}", spec.id),
            slave_ids: lab_ids,
            fusion: bot_cfg.fusion,
            execution: BacktestExecutionConfig {
                capital,
                execution: lab_execution,
                risk: bot_cfg.risk.clone(),
            },
        },
    };

    let series_for_backtest = Arc::clone(series);
    let spec_for_backtest = spec.clone();
    let computed = tokio::task::spawn_blocking(move || {
        let baseline = run_backtest_with_slaves(
            &baseline_request,
            series_for_backtest.as_ref(),
            Vec::new(),
            Vec::new(),
        );
        let extra_slaves = dynamic::from_specs(std::slice::from_ref(&spec_for_backtest));
        let extra_specs = vec![dynamic::slave_spec(&spec_for_backtest)];
        let lab = run_backtest_with_slaves(
            &lab_request,
            series_for_backtest.as_ref(),
            extra_slaves,
            extra_specs,
        );
        (baseline, lab)
    })
    .await;

    let (baseline, report) = match computed {
        Ok((Ok(baseline), Ok(report))) => (baseline, report),
        Ok((Err(error), _)) | Ok((_, Err(error))) => {
            return outcome.rejected(format!("backtest failed: {error}"))
        }
        Err(error) => return outcome.rejected(format!("backtest worker failed: {error}")),
    };

    let (passed, reasons) = evaluate(cfg, &report, &baseline);
    outcome.backtest = Some(serde_json::json!({
        "lab": &report,
        "baseline": &baseline,
        "reasons": &reasons,
    }));

    let deployable = passed
        && match bot.mode.as_str() {
            "paper" => cfg.auto_apply_paper,
            "live" => cfg.auto_apply_live,
            _ => false,
        };
    let mut status = if !passed {
        "rejected"
    } else if deployable {
        "promoted"
    } else {
        "candidate"
    };
    outcome.reason = if !passed {
        reasons.join("; ")
    } else if deployable {
        "holdout and baseline checks passed".to_string()
    } else {
        "holdout and baseline checks passed; awaiting operator promotion".to_string()
    };

    let inserted = db::platform_algo_lab::insert(
        database.pool(),
        &db::platform_algo_lab::NewLabSlave {
            slug: spec.id.clone(),
            name: spec.name.clone(),
            kind: spec.kind.clone(),
            source: spec.source.clone(),
            params: spec.params.clone(),
            timeframes: serde_json::json!(spec.timeframes),
            vote_eligible: spec.vote_eligible,
            status: status.to_string(),
            origin: serde_json::json!({
                "model": llm.label(),
                "thesis": idea.thesis,
                "queries": queries,
                "hits": snippets.len(),
                "hedge": hedge,
                "bot_id": bot.id,
            }),
            backtest: outcome.backtest.clone(),
        },
    )
    .await;

    let stored = match inserted {
        Ok(row) => row,
        Err(error) => {
            return outcome.rejected(format!("lab row could not be stored: {error}"))
        }
    };

    if deployable {
        let details = serde_json::json!({
            "slug": spec.id,
            "kind": spec.kind,
            "holdout": &report.holdout,
            "hedge": hedge,
        });
        match deploy(database, bot, &spec, &lab_execution, details).await {
            Ok(()) => {
                outcome.deployed = true;
                notify_platform_algo_telegram(format!(
                    "Platform strategy lab\ndeployed {} ({}) - holdout {:+.2}% - {} trades - drawdown {:.2}%",
                    spec.id,
                    spec.kind,
                    report.holdout.net_return_pct,
                    report.holdout.closed_trades,
                    report.holdout.max_drawdown_pct
                ));
            }
            Err(error) => {
                status = "candidate";
                outcome.reason = format!("passed the backtest but was not deployed: {error}");
                let _ = db::platform_algo_lab::set_status(database.pool(), stored.id, "candidate").await;
            }
        }
    }

    outcome.status = status.to_string();
    outcome
}

/// Deploy one lab strategy to the bot as a runtime-registered slave.
async fn deploy(
    database: &db::Database,
    bot: &db::platform_algo::PlatformAlgoBotRow,
    spec: &DynamicSlaveSpec,
    execution: &PaperExecutionConfig,
    details: serde_json::Value,
) -> Result<(), String> {
    ensure_promotion_allowed(database, bot).await?;
    let mut specs =
        config_from_row(bot, symbols_from_json(&bot.symbol_universe).unwrap_or_default()).slaves;
    let lab_spec = dynamic::slave_spec(spec);
    match specs.iter_mut().find(|existing| existing.id == lab_spec.id) {
        Some(existing) => *existing = lab_spec,
        None => specs.push(lab_spec),
    }
    let updated = db::platform_algo::apply_strategy_candidate(
        database.pool(),
        bot.id,
        Some(serde_json::to_value(&specs).map_err(|error| error.to_string())?),
        None,
        Some(serde_json::to_value(execution).map_err(|error| error.to_string())?),
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .map_err(|error| error.to_string())?;
    if !updated {
        return Err("platform bot disappeared before deployment".to_string());
    }
    db::platform_algo::record_operator_action(
        database.pool(),
        Some(bot.id),
        "platform-strategy-lab",
        "lab_slave_deployed",
        details,
    )
    .await
    .map_err(|error| error.to_string())?;
    Ok(())
}

async fn research(state: &AppState, idea: &Idea, cfg: &LabConfig) -> (Vec<String>, Vec<String>) {
    let mut queries: Vec<String> = idea
        .search_queries
        .iter()
        .map(|query| query.trim().to_string())
        .filter(|query| !query.is_empty())
        .take(3)
        .collect();
    if queries.is_empty() {
        queries.push(format!("{} trading strategy", idea.name.trim()));
    }
    let mut snippets = Vec::new();
    if !cfg.search {
        return (queries, snippets);
    }
    for query in &queries {
        let mut found = false;
        if let Some(searcher) = state.web_search.as_ref() {
            if let Ok(hits) = searcher.search(query, None, None).await {
                for hit in hits.into_iter().take(4) {
                    snippets.push(format!(
                        "{} - {} ({})",
                        truncate(&hit.title, 120),
                        truncate(&hit.snippet, 240),
                        hit.url
                    ));
                }
                found = true;
            }
        }
        if !found {
            for snippet in web_search_snippets(query, 4).await {
                snippets.push(truncate(&snippet, 240));
            }
        }
    }
    (queries, snippets)
}

async fn synthesize(
    llm: &LoopLlmConfig,
    idea: &Idea,
    snippets: &[String],
    ladder: &[String],
) -> Result<Synthesis, String> {
    let research_block = if snippets.is_empty() {
        "No web research was available; rely on the thesis alone.".to_string()
    } else {
        snippets
            .iter()
            .map(|snippet| format!("- {snippet}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let user = format!(
        "Idea: {}\nThesis: {}\nLadder timeframes: {}\nResearch snippets:\n{}",
        idea.name,
        idea.thesis,
        ladder.join(", "),
        research_block
    );
    let reply = llm.complete(SPEC_SYSTEM, &user, 1600).await?;
    let value = extract_json(&reply)?;
    serde_json::from_value::<Synthesis>(value)
        .map_err(|error| format!("spec envelope does not match the schema: {error}"))
}

fn evaluate(
    cfg: &LabConfig,
    report: &BacktestReport,
    baseline: &BacktestReport,
) -> (bool, Vec<String>) {
    let mut reasons = Vec::new();
    if report.holdout.closed_trades < cfg.min_holdout_trades {
        reasons.push(format!(
            "holdout closed trades {} < {}",
            report.holdout.closed_trades, cfg.min_holdout_trades
        ));
    }
    if report.holdout.net_return_pct <= cfg.min_holdout_return_pct {
        reasons.push(format!(
            "holdout net return {:.2}% <= {:.2}%",
            report.holdout.net_return_pct, cfg.min_holdout_return_pct
        ));
    }
    if report.holdout.max_drawdown_pct > cfg.max_holdout_drawdown_pct {
        reasons.push(format!(
            "holdout drawdown {:.2}% > {:.2}%",
            report.holdout.max_drawdown_pct, cfg.max_holdout_drawdown_pct
        ));
    }
    if report.combined.net_return_pct <= cfg.min_combined_return_pct {
        reasons.push(format!(
            "combined net return {:.2}% <= {:.2}%",
            report.combined.net_return_pct, cfg.min_combined_return_pct
        ));
    }
    if report.holdout.objective_score < baseline.holdout.objective_score {
        reasons.push(format!(
            "holdout objective {:.4} is worse than the baseline roster {:.4}",
            report.holdout.objective_score, baseline.holdout.objective_score
        ));
    }
    (reasons.is_empty(), reasons)
}

/// The execution config this bot actually runs with.
///
/// The environment supplies the defaults and a per-bot document stored by an
/// earlier deployment is overlaid on top, so deploying a lab strategy never
/// resets execution settings the bot already carries.
async fn execution_base(database: &db::Database, bot_id: uuid::Uuid) -> PaperExecutionConfig {
    let mut cfg = exec_config_from_env();
    match db::platform_algo::bot_execution(database.pool(), bot_id).await {
        Ok(stored) => apply_stored_execution(&mut cfg, &stored),
        Err(error) => tracing::warn!(
            %error,
            "stored execution config could not be read; the environment defaults are used"
        ),
    }
    cfg
}

/// The bot a stored lab row was researched for, when it is still recorded.
///
/// Promotion and retirement act on that bot rather than on whatever bot happens
/// to be active now, so a strategy can never be deployed to the wrong bot.
fn origin_bot_id(row: &db::platform_algo_lab::LabSlaveRow) -> Option<uuid::Uuid> {
    row.origin
        .get("bot_id")
        .and_then(serde_json::Value::as_str)
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
}

/// The hedge rule a candidate proposes.
///
/// `None` means there is no usable proposal: the model returned nothing, or the
/// rule it returned was switched off or out of range. The caller then keeps the
/// hedge rule the bot already runs with, so a strategy that does not need a
/// hedge can never silently switch hedging off for the whole bot.
fn parse_hedge(raw: Option<&serde_json::Value>) -> Option<HedgeRule> {
    let value = raw.filter(|value| value.is_object())?;
    let mut rule = HedgeRule::default();
    if let Some(enabled) = value.get("enabled").and_then(serde_json::Value::as_bool) {
        rule.enabled = enabled;
    }
    for (key, slot) in [
        ("trigger_pct", &mut rule.trigger_pct),
        ("ratio", &mut rule.ratio),
        ("stop_pct", &mut rule.stop_pct),
        ("target_pct", &mut rule.target_pct),
    ] {
        // An explicit value that cannot be sized is refused rather than
        // silently replaced by the default.
        if let Some(raw) = value.get(key) {
            *slot = raw.as_f64().filter(|parsed| parsed.is_finite() && *parsed > 0.0)?;
        }
    }
    rule.enabled.then_some(rule).filter(HedgeRule::is_usable)
}

fn extract_json(text: &str) -> Result<serde_json::Value, String> {
    let start = text
        .find('{')
        .ok_or_else(|| "no JSON object in the model reply".to_string())?;
    let end = text
        .rfind('}')
        .ok_or_else(|| "no JSON object in the model reply".to_string())?;
    if end < start {
        return Err("malformed JSON object in the model reply".to_string());
    }
    serde_json::from_str(&text[start..=end])
        .map_err(|error| format!("model reply is not JSON: {error}"))
}

fn normalize_slug(raw: &str, fallback: &str) -> String {
    let base = if raw.trim().is_empty() { fallback } else { raw };
    let mut out = String::from("lab_");
    for ch in base.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out == "lab" {
        out.push_str("_strategy");
    }
    out.truncate(64);
    while out.ends_with('_') {
        out.pop();
    }
    out
}

async fn unique_slug(database: &db::Database, base: &str) -> Result<String, String> {
    let suffixes = std::iter::once(String::new()).chain((2..=9).map(|n| format!("_{n}")));
    for suffix in suffixes {
        let candidate = format!("{base}{suffix}");
        if candidate.len() > 64 {
            break;
        }
        match db::platform_algo_lab::get_by_slug(database.pool(), &candidate).await {
            Ok(None) => return Ok(candidate),
            Ok(Some(_)) => continue,
            Err(error) => return Err(format!("lab slug lookup failed: {error}")),
        }
    }
    Err("no free slug for this idea".to_string())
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

/// POST /platform/algo/lab/run - invent, research, backtest and deploy.
pub async fn run_lab(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<LabRunRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let result = run_cycle(&state, req.bot_id, req.venue.as_deref(), req.max_ideas).await?;
    Ok(Json(result))
}

/// GET /platform/algo/lab/slaves - stored lab strategies.
pub async fn list_slaves(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(query): ApiQuery<LabListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let rows = db::platform_algo_lab::list(database.pool(), query.status.as_deref())
        .await
        .map_err(|error| ApiError::internal(format!("list lab slaves failed: {error}")))?;
    Ok(Json(serde_json::json!({"ok": true, "slaves": rows})))
}

/// POST /platform/algo/lab/slaves/{id}/promote - deploy a stored candidate.
pub async fn promote_slave(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Path(id): Path<uuid::Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let row = db::platform_algo_lab::get(database.pool(), id)
        .await
        .map_err(|error| ApiError::internal(format!("load lab slave failed: {error}")))?
        .ok_or_else(|| ApiError::not_found(format!("lab slave {id} not found")))?;
    let value = db::platform_algo_lab::to_dynamic_spec(&row)
        .ok_or_else(|| ApiError::bad_request("INVALID_SPEC", "stored row cannot be converted"))?;
    let spec: DynamicSlaveSpec = serde_json::from_value(value).map_err(|error| {
        ApiError::bad_request("INVALID_SPEC", format!("stored spec is not usable: {error}"))
    })?;
    dynamic::validate_spec(&spec)
        .map_err(|error| ApiError::bad_request("INVALID_SPEC", error))?;
    let bot = resolve_bot(&database, origin_bot_id(&row), None).await?;
    let base = execution_base(&database, bot.id).await;
    let hedge = parse_hedge(row.origin.get("hedge")).unwrap_or(base.hedge);
    let execution = PaperExecutionConfig { hedge, ..base };
    let details = serde_json::json!({
        "slug": spec.id,
        "kind": spec.kind,
        "source": "operator_promotion",
        "hedge": hedge,
    });
    deploy(&database, &bot, &spec, &execution, details)
        .await
        .map_err(|error| ApiError::bad_request("DEPLOY_FAILED", error))?;
    db::platform_algo_lab::set_status(database.pool(), id, "promoted")
        .await
        .map_err(|error| ApiError::internal(format!("status update failed: {error}")))?;
    Ok(Json(
        serde_json::json!({"ok": true, "slug": spec.id, "bot_id": bot.id}),
    ))
}

/// POST /platform/algo/lab/slaves/{id}/retire - stop a deployed strategy.
pub async fn retire_slave(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Path(id): Path<uuid::Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let row = db::platform_algo_lab::get(database.pool(), id)
        .await
        .map_err(|error| ApiError::internal(format!("load lab slave failed: {error}")))?
        .ok_or_else(|| ApiError::not_found(format!("lab slave {id} not found")))?;
    let bot = resolve_bot(&database, origin_bot_id(&row), None).await?;
    let mut specs =
        config_from_row(&bot, symbols_from_json(&bot.symbol_universe).unwrap_or_default()).slaves;
    for spec in specs.iter_mut().filter(|spec| spec.id == row.slug) {
        spec.enabled = false;
        spec.vote_eligible = false;
    }
    db::platform_algo::apply_strategy_candidate(
        database.pool(),
        bot.id,
        Some(serde_json::to_value(&specs).map_err(|error| ApiError::internal(error.to_string()))?),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .map_err(|error| ApiError::internal(format!("bot update failed: {error}")))?;
    db::platform_algo_lab::set_status(database.pool(), id, "retired")
        .await
        .map_err(|error| ApiError::internal(format!("status update failed: {error}")))?;
    Ok(Json(
        serde_json::json!({"ok": true, "slug": row.slug, "status": "retired"}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use platform_algo::backtest::BacktestMetrics;
    use platform_algo::FusionPolicy;

    fn lab_config() -> LabConfig {
        LabConfig {
            max_ideas: 2,
            min_holdout_trades: 10,
            min_holdout_return_pct: 0.0,
            max_holdout_drawdown_pct: 20.0,
            min_combined_return_pct: 0.0,
            auto_apply_paper: true,
            auto_apply_live: false,
            search: false,
            lookback_bars: 400,
            train_fraction: 0.7,
            min_completed_candles: 30,
        }
    }

    fn metrics(
        closed_trades: u64,
        net_return_pct: f64,
        max_drawdown_pct: f64,
        objective_score: f64,
    ) -> BacktestMetrics {
        BacktestMetrics {
            closed_trades,
            net_return_pct,
            max_drawdown_pct,
            objective_score,
            ..BacktestMetrics::default()
        }
    }

    fn report(holdout: BacktestMetrics, combined: BacktestMetrics) -> BacktestReport {
        BacktestReport {
            candidate: StrategyCandidate {
                name: "lab:test".to_string(),
                slave_ids: Vec::new(),
                fusion: FusionPolicy::default(),
                execution: BacktestExecutionConfig::default(),
            },
            train: BacktestMetrics::default(),
            holdout,
            combined,
            symbols: 1,
            bars_evaluated: 400,
            warnings: Vec::new(),
        }
    }

    /// The Pine example exactly as the spec prompt documents it.
    ///
    /// Read back out of the prompt on purpose: if the prompt ever documents a
    /// script the vetter refuses, every pine idea the model sends would be
    /// rejected after the fact and this test fails instead.
    fn prompt_pine_example() -> String {
        let header = SPEC_SYSTEM
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with("//@pine_lite"))
            .expect("the prompt documents the annotation line");
        let mut source = String::from(header);
        let mut started = false;
        for line in SPEC_SYSTEM.lines().map(str::trim) {
            if !started && line.starts_with("fast = ta.ema") {
                started = true;
            }
            if started {
                source.push('\n');
                source.push_str(line);
                if line.starts_with("plot(strength") {
                    break;
                }
            }
        }
        assert!(started, "the prompt documents a pine example");
        source.push('\n');
        source
    }

    #[test]
    fn the_prompt_pine_example_vets() {
        let source = prompt_pine_example();
        let vetted = pine_lite::vet(&source);
        assert!(vetted.is_ok(), "the prompt's own example must vet: {vetted:?}");
        let spec = DynamicSlaveSpec {
            id: "lab_prompt_example".to_string(),
            name: "prompt example".to_string(),
            kind: "pine".to_string(),
            source: Some(source),
            params: serde_json::Value::Null,
            timeframes: Vec::new(),
            vote_eligible: true,
        };
        assert!(dynamic::validate_spec(&spec).is_ok());
    }

    #[test]
    fn the_documented_rule_shape_parses_and_validates() {
        let spec: DynamicSlaveSpec = serde_json::from_value(serde_json::json!({
            "id": "lab_rsi_reversion",
            "name": "RSI reversion",
            "kind": "rules",
            "vote_eligible": true,
            "timeframes": ["15m", "1h"],
            "params": {"rules": [
                {"indicator": "rsi", "period": 14, "op": "lt", "value": 30.0,
                 "bias": "bullish", "strength": 0.7},
                {"indicator": "ema_trend", "fast": 9, "slow": 21, "op": "gt", "value": 0.0,
                 "bias": "bullish", "strength": 0.5, "timeframe": "1h"}
            ]}
        }))
        .expect("the documented rule shape deserializes");
        assert!(dynamic::validate_spec(&spec).is_ok());
    }

    #[test]
    fn the_documented_envelopes_deserialize() {
        let batch: IdeaBatch = serde_json::from_value(serde_json::json!({
            "ideas": [{
                "slug": "lab_x", "name": "n", "thesis": "t", "search_queries": ["q"],
                "hedge": {"enabled": true, "trigger_pct": 0.6, "ratio": 0.5,
                          "stop_pct": 1.0, "target_pct": 1.5}
            }]
        }))
        .expect("idea envelope");
        assert_eq!(batch.ideas.len(), 1);
        assert_eq!(batch.ideas[0].search_queries.len(), 1);

        let synthesis: Synthesis = serde_json::from_value(serde_json::json!({
            "spec": {"id": "lab_x", "kind": "rules", "params": {"rules": []}},
            "hedge": {"enabled": false}
        }))
        .expect("spec envelope");
        assert_eq!(synthesis.spec["id"], "lab_x");
        // The spec itself is required: an envelope without one must not parse.
        assert!(serde_json::from_value::<Synthesis>(serde_json::json!({"hedge": {}})).is_err());
    }

    #[test]
    fn extract_json_tolerates_prose_but_not_nonsense() {
        let value = extract_json("sure:\n{\"ideas\":[{\"slug\":\"lab_x\"}]}\nthat is all")
            .expect("json object inside prose");
        assert_eq!(value["ideas"][0]["slug"], "lab_x");
        assert!(extract_json("no object here").is_err());
        assert!(extract_json("{ not json }").is_err());
    }

    #[test]
    fn only_an_enabled_usable_hedge_is_proposed() {
        let usable = parse_hedge(Some(&serde_json::json!({
            "enabled": true, "trigger_pct": 0.8, "ratio": 0.5, "stop_pct": 1.0, "target_pct": 1.5
        })))
        .expect("a usable rule");
        assert!(usable.enabled);
        assert!((usable.trigger_pct - 0.8).abs() < f64::EPSILON);

        assert!(parse_hedge(None).is_none());
        assert!(parse_hedge(Some(&serde_json::json!("hedge"))).is_none());
        assert!(parse_hedge(Some(&serde_json::json!({"enabled": false}))).is_none());
        // A ratio above 1 cannot be sized against the primary leg.
        assert!(parse_hedge(Some(&serde_json::json!({"enabled": true, "ratio": 2.0}))).is_none());
        // An explicit nonsense value is refused rather than silently defaulted.
        assert!(parse_hedge(Some(&serde_json::json!({"enabled": true, "trigger_pct": -1.0}))).is_none());
        assert!(parse_hedge(Some(&serde_json::json!({"enabled": true, "stop_pct": null}))).is_none());
    }

    #[test]
    fn normalized_slugs_always_satisfy_the_database_constraint() {
        let long = "a".repeat(200);
        for raw in [
            "",
            "  ",
            "!!!",
            "Lab My Idea",
            "lab_",
            "x",
            "Ünïcødé idea",
            long.as_str(),
            "already_lab_prefixed",
        ] {
            let slug = normalize_slug(raw, "fallback idea");
            assert!(slug.starts_with("lab_"), "{raw:?} -> {slug}");
            assert!(slug.len() <= 64, "{raw:?} -> {slug}");
            assert!(slug.len() > 4, "{raw:?} -> {slug}");
            assert!(
                slug.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "{raw:?} -> {slug}"
            );
            assert!(!slug.ends_with('_'), "{raw:?} -> {slug}");
        }
        assert_eq!(normalize_slug("Momentum Fade!", ""), "lab_momentum_fade");
        assert_eq!(normalize_slug("", "fallback idea"), "lab_fallback_idea");
        assert_eq!(normalize_slug("!!!", ""), "lab_strategy");
    }

    #[test]
    fn evaluate_requires_holdout_edge_and_a_baseline_beat() {
        let cfg = lab_config();
        let baseline = report(metrics(20, 1.0, 5.0, 0.50), metrics(20, 2.0, 6.0, 0.60));

        let good = report(metrics(20, 3.0, 5.0, 0.55), metrics(20, 4.0, 6.0, 0.65));
        let (passed, reasons) = evaluate(&cfg, &good, &baseline);
        assert!(passed, "{reasons:?}");

        let too_few = report(metrics(9, 3.0, 5.0, 0.55), metrics(20, 4.0, 6.0, 0.65));
        let (passed, reasons) = evaluate(&cfg, &too_few, &baseline);
        assert!(!passed);
        assert!(
            reasons.iter().any(|reason| reason.contains("closed trades")),
            "{reasons:?}"
        );

        let flat = report(metrics(20, 0.0, 5.0, 0.55), metrics(20, 4.0, 6.0, 0.65));
        assert!(!evaluate(&cfg, &flat, &baseline).0);

        let deep = report(metrics(20, 3.0, 25.0, 0.55), metrics(20, 4.0, 6.0, 0.65));
        assert!(!evaluate(&cfg, &deep, &baseline).0);

        let combined_flat = report(metrics(20, 3.0, 5.0, 0.55), metrics(20, 0.0, 6.0, 0.65));
        assert!(!evaluate(&cfg, &combined_flat, &baseline).0);

        let worse = report(metrics(20, 3.0, 5.0, 0.45), metrics(20, 4.0, 6.0, 0.65));
        let (passed, reasons) = evaluate(&cfg, &worse, &baseline);
        assert!(!passed);
        assert!(
            reasons.iter().any(|reason| reason.contains("baseline")),
            "{reasons:?}"
        );
    }

    #[test]
    fn truncate_keeps_short_text_and_marks_the_cut() {
        assert_eq!(truncate("  short  ", 10), "short");
        let cut = truncate("abcdefghij", 4);
        assert_eq!(cut, "abcd…");
    }
}
