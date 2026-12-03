//! Parameter sweep over `threshold()` -- the tuning grid for generated logic.
//!
//! ## Why this exists
//!
//! A generated document's numbers are guesses. `threshold(x)` exists in the
//! DSL precisely so the tunable ones are *marked* ("the future parameter sweep
//! has an explicit, greppable marker" -- `expr.rs`), and this module is the
//! sweep that marker was waiting for. Every `threshold(n)` in a document is
//! replaced across a small multiplicative grid, each variant is re-validated
//! and replayed, and the results come back as one table the chat can render:
//! which values made money, which lost it, and whether the middle of the grid
//! is stable or a lucky spike.
//!
//! ## Why the sweep is textual, not structural
//!
//! Conditions are stored as source strings in the schema, and a substitution
//! over the parsed [`Expr`] tree would need a writer that re-renders exactly
//! what the parser accepted -- a second serializer, kept in step with the
//! grammar. The substitution below works on the YAML text instead, and every
//! rewritten document goes back through [`parse_and_validate`] before it is
//! allowed to run. A mangled document does not backtest wrongly; it fails to
//! parse, and that variant is reported as skipped rather than silently used.

use backtester::replay::{run_backtest, ReplayConfig, ReplayInput};
use serde::Serialize;
use strategy_dsl::StrategyDocument;
use strategy_runtime::{RuntimeConfig, StrategyEngine};

/// How many grid points one `threshold()` is swept over.
///
/// Five points per parameter, one parameter at a time: `0.5x, 0.75x, 1x, 1.5x,
/// 2x` around the value the author wrote. A finer grid multiplies the replay
/// count linearly -- a week of 5m candles is a few seconds a run, and a sweep
/// that took minutes would not be run from a chat.
pub const GRID_MULTIPLIERS: [f64; 5] = [0.5, 0.75, 1.0, 1.5, 2.0];

/// The most `threshold()`s one document may sweep.
///
/// One parameter per sweep keeps the cost linear in candles loaded once. A
/// document with five thresholds sweeps five times over the same window --
/// already a minute of replay -- and a cartesian product over five of them
/// would be 3,125 runs, which is a batch job and not a chat feature.
pub const MAX_SWEEP_PARAMS: usize = 3;

/// The result of sweeping one `threshold()` in a document.
#[derive(Debug, Clone, Serialize)]
pub struct SweepResult {
    /// The condition path the parameter lives in, e.g. `entry.all_of[0]`.
    pub condition: String,
    /// The `threshold(N)` argument as the document wrote it.
    pub base_value: f64,
    /// One row per grid point, in ascending multiplier order.
    pub points: Vec<SweepPoint>,
    /// Grid points that failed to run, with the reason. A variant the
    /// validator refuses is a result, not an error: it tells the user the
    /// parameter has edges.
    pub skipped: Vec<String>,
}

/// One grid point: a value, and what it did.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct SweepPoint {
    /// The multiplier this point tested.
    pub multiplier: f64,
    /// The threshold value that ran (`base_value * multiplier`).
    pub value: f64,
    /// Completed trades.
    pub trades: u32,
    /// Fraction of trades that made money.
    pub win_rate: f64,
    /// Total R over the window.
    pub net_r: f64,
    /// Mean R per trade.
    pub average_r: f64,
    /// Largest peak-to-trough fall of the R curve, positive.
    pub max_drawdown_r: f64,
}

/// Everything the sweep needs beyond the document itself.
pub struct SweepInput {
    /// The source text, exactly as stored. Substitution happens here.
    pub source: String,
    /// Symbol to replay.
    pub symbol: String,
    /// Window start, unix nanos.
    pub from_ns: i64,
    /// Window end, unix nanos.
    pub to_ns: i64,
    /// The candle series, already loaded. Loaded **once** and shared by every
    /// variant: the sweep replays N documents over one dataset, and loading
    /// the window N times would be N database trips for identical bytes.
    pub series: std::collections::BTreeMap<String, Vec<analytics_core::types::Candle>>,
}

/// Maximum number of full parameter combinations in one interactive search.
pub const MAX_GOAL_SEARCH_CANDIDATES: usize = 125;
/// Bound concurrent candidate replays on the API worker.
pub const MAX_GOAL_SEARCH_WORKERS: usize = 4;

/// User-selected in-sample objectives. At least one objective is required.
#[derive(Debug, Clone, Copy, Default, serde::Deserialize)]
pub struct SearchGoals {
    /// Minimum completed trades in each scored window.
    pub min_trades: Option<u32>,
    /// Minimum fraction of profitable closed trades.
    pub min_win_rate: Option<f64>,
    /// Minimum gross-profit / gross-loss ratio.
    pub min_profit_factor: Option<f64>,
    /// Minimum summed return in R; negative goals are allowed.
    pub min_net_r: Option<f64>,
    /// Maximum peak-to-trough drawdown in R.
    pub max_drawdown_r: Option<f64>,
}

/// Inputs for a chronological, in-sample-ranked threshold search.
pub struct GoalSearchInput {
    /// Validated strategy source as stored.
    pub source: String,
    /// Market symbol.
    pub symbol: String,
    /// Inclusive search start, unix nanoseconds.
    pub from_ns: i64,
    /// Inclusive search end, unix nanoseconds.
    pub to_ns: i64,
    /// Percentage of the window reserved for in-sample ranking.
    pub in_sample_pct: u8,
    /// Slippage on each market-order fill, in basis points.
    pub slippage_bps: f64,
    /// Commission per side, in basis points.
    pub commission_bps: f64,
    /// Objectives used for candidate ranking and evaluation.
    pub goals: SearchGoals,
    /// Candles shared by every candidate replay.
    pub series: std::collections::BTreeMap<String, Vec<analytics_core::types::Candle>>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct SearchMetrics {
    /// Completed trades.
    pub trades: u32,
    /// Fraction of profitable trades.
    pub win_rate: f64,
    /// Gross profit divided by gross loss.
    pub profit_factor: f64,
    /// Sum of trade returns in R.
    pub net_r: f64,
    /// Mean trade return in R.
    pub average_r: f64,
    /// Peak-to-trough drawdown in R.
    pub max_drawdown_r: f64,
    /// Annualized per-trade Sharpe ratio.
    pub sharpe_ratio: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchedThreshold {
    /// Condition path for this parameter.
    pub condition: String,
    /// Tested threshold value.
    pub value: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GoalSearchCandidate {
    /// Threshold values used for this candidate.
    pub thresholds: Vec<SearchedThreshold>,
    /// Metrics on the in-sample window.
    pub in_sample: SearchMetrics,
    /// Metrics on the later holdout window.
    pub holdout: SearchMetrics,
    /// Number of objectives satisfied in-sample.
    pub in_sample_goals_met: usize,
    /// Number of objectives satisfied on holdout.
    pub holdout_goals_met: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct GoalSearchResult {
    /// First nanosecond assigned to the holdout window.
    pub split_at_ns: i64,
    /// Candidates ranked using only in-sample results.
    pub candidates: Vec<GoalSearchCandidate>,
    /// Candidate-specific validation or replay failures.
    pub skipped: Vec<String>,
}

impl From<&backtester::BacktestReport> for SearchMetrics {
    fn from(report: &backtester::BacktestReport) -> Self {
        Self {
            trades: report.total_trades,
            win_rate: report.win_rate,
            profit_factor: report.profit_factor,
            net_r: report.net_return_pct,
            average_r: report.average_r,
            max_drawdown_r: report.max_drawdown_pct,
            sharpe_ratio: report.sharpe_ratio,
        }
    }
}

impl SearchMetrics {
    fn goals_met(&self, goals: SearchGoals) -> usize {
        [
            goals.min_trades.map(|goal| self.trades >= goal),
            goals.min_win_rate.map(|goal| self.win_rate >= goal),
            goals
                .min_profit_factor
                .map(|goal| self.profit_factor >= goal),
            goals.min_net_r.map(|goal| self.net_r >= goal),
            goals.max_drawdown_r.map(|goal| self.max_drawdown_r <= goal),
        ]
        .into_iter()
        .flatten()
        .filter(|met| *met)
        .count()
    }
}

type GoalSearchWork = (usize, String, Vec<SearchedThreshold>);

fn evaluate_goal_search_chunk(
    input: &GoalSearchInput,
    replay_input: &ReplayInput,
    split_at_ns: i64,
    work: &[GoalSearchWork],
) -> Result<(Vec<GoalSearchCandidate>, Vec<String>), String> {
    let mut candidates = Vec::new();
    let mut skipped = Vec::new();
    for (combination, source, searched_thresholds) in work {
        let validated = match strategy_dsl::parse_and_validate(source) {
            Ok(validated) => validated,
            Err(error) => {
                skipped.push(format!("candidate {combination}: {error}"));
                continue;
            }
        };
        let mut engine = StrategyEngine::new(&validated, RuntimeConfig::default())
            .map_err(|error| format!("a searched variant is not runnable: {error}"))?;
        let in_sample = run_backtest(
            &mut engine,
            replay_input,
            &ReplayConfig {
                symbol: input.symbol.clone(),
                from: input.from_ns,
                to: split_at_ns - 1,
                simulator: strategy_runtime::SimulatorConfig {
                    slippage_bps: input.slippage_bps,
                    commission_bps: input.commission_bps,
                    ..strategy_runtime::SimulatorConfig::default()
                },
                ..ReplayConfig::default()
            },
        )
        .map_err(|error| format!("in-sample replay failed: {error}"))?;
        let mut engine = StrategyEngine::new(&validated, RuntimeConfig::default())
            .map_err(|error| format!("a searched variant is not runnable: {error}"))?;
        let holdout = run_backtest(
            &mut engine,
            replay_input,
            &ReplayConfig {
                symbol: input.symbol.clone(),
                from: split_at_ns,
                to: input.to_ns,
                simulator: strategy_runtime::SimulatorConfig {
                    slippage_bps: input.slippage_bps,
                    commission_bps: input.commission_bps,
                    ..strategy_runtime::SimulatorConfig::default()
                },
                ..ReplayConfig::default()
            },
        )
        .map_err(|error| format!("holdout replay failed: {error}"))?;
        let in_sample = SearchMetrics::from(&in_sample);
        let holdout = SearchMetrics::from(&holdout);
        candidates.push(GoalSearchCandidate {
            thresholds: searched_thresholds.clone(),
            in_sample_goals_met: in_sample.goals_met(input.goals),
            holdout_goals_met: holdout.goals_met(input.goals),
            in_sample,
            holdout,
        });
    }
    Ok((candidates, skipped))
}

fn compare_goal_candidates(
    left: &GoalSearchCandidate,
    right: &GoalSearchCandidate,
) -> std::cmp::Ordering {
    right
        .in_sample_goals_met
        .cmp(&left.in_sample_goals_met)
        .then_with(|| right.in_sample.net_r.total_cmp(&left.in_sample.net_r))
        .then_with(|| {
            left.in_sample
                .max_drawdown_r
                .total_cmp(&right.in_sample.max_drawdown_r)
        })
}

/// Search threshold combinations, rank on in-sample objectives, then report
/// the chronological holdout without using it to select or order candidates.
pub fn goal_search(input: &GoalSearchInput) -> Result<GoalSearchResult, String> {
    let workers = std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .min(MAX_GOAL_SEARCH_WORKERS);
    goal_search_with_workers(input, workers)
}

fn goal_search_with_workers(
    input: &GoalSearchInput,
    worker_count: usize,
) -> Result<GoalSearchResult, String> {
    if !(50..=90).contains(&input.in_sample_pct) {
        return Err("in_sample_pct must be between 50 and 90".into());
    }
    if input.to_ns <= input.from_ns {
        return Err("search window must have a positive duration".into());
    }
    if !input.commission_bps.is_finite() || !(0.0..=10_000.0).contains(&input.commission_bps) {
        return Err("commission_bps must be between 0 and 10000".into());
    }
    if !input.slippage_bps.is_finite() || !(0.0..=10_000.0).contains(&input.slippage_bps) {
        return Err("slippage_bps must be between 0 and 10000".into());
    }
    if [
        input.goals.min_trades.is_some(),
        input.goals.min_win_rate.is_some(),
        input.goals.min_profit_factor.is_some(),
        input.goals.min_net_r.is_some(),
        input.goals.max_drawdown_r.is_some(),
    ]
    .into_iter()
    .all(|set| !set)
    {
        return Err("at least one search goal is required".into());
    }
    if input
        .goals
        .min_win_rate
        .is_some_and(|value| !(0.0..=1.0).contains(&value))
    {
        return Err("min_win_rate must be between 0 and 1".into());
    }
    if input
        .goals
        .min_profit_factor
        .is_some_and(|value| !value.is_finite() || value < 0.0)
    {
        return Err("min_profit_factor must be a finite non-negative number".into());
    }
    if input
        .goals
        .min_net_r
        .is_some_and(|value| !value.is_finite())
    {
        return Err("min_net_r must be finite".into());
    }
    if input
        .goals
        .max_drawdown_r
        .is_some_and(|value| !value.is_finite() || value < 0.0)
    {
        return Err("max_drawdown_r must be a finite non-negative number".into());
    }

    let validated = strategy_dsl::parse_and_validate(&input.source)
        .map_err(|error| format!("the stored document does not parse: {error}"))?;
    let thresholds = find_thresholds(validated.document());
    if thresholds.is_empty() {
        return Ok(GoalSearchResult {
            split_at_ns: input.from_ns,
            candidates: Vec::new(),
            skipped: vec!["This strategy has no threshold() parameters to search.".into()],
        });
    }
    let thresholds = &thresholds[..thresholds.len().min(MAX_SWEEP_PARAMS)];
    let replay_input = ReplayInput::new(validated.document(), input.series.clone())
        .map_err(|error| format!("the search input was incomplete: {error}"))?;
    let split_at_ns =
        input.from_ns + ((input.to_ns - input.from_ns) / 100) * i64::from(input.in_sample_pct);

    let combinations =
        (0..thresholds.len()).fold(1usize, |count, _| count * GRID_MULTIPLIERS.len());
    let mut work = Vec::with_capacity(combinations.min(MAX_GOAL_SEARCH_CANDIDATES));
    for combination in 0..combinations.min(MAX_GOAL_SEARCH_CANDIDATES) {
        let mut source = input.source.clone();
        let mut searched_thresholds = Vec::with_capacity(thresholds.len());
        let mut remainder = combination;
        for (index, (condition, base_value)) in thresholds.iter().enumerate() {
            let multiplier_index = remainder % GRID_MULTIPLIERS.len();
            remainder /= GRID_MULTIPLIERS.len();
            let value = base_value * GRID_MULTIPLIERS[multiplier_index];
            source = rewrite_nth_threshold(&source, index, value)?;
            searched_thresholds.push(SearchedThreshold {
                condition: condition.clone(),
                value,
            });
        }
        work.push((combination, source, searched_thresholds));
    }

    let worker_count = worker_count.max(1).min(work.len());
    let chunk_size = work.len().div_ceil(worker_count);
    let chunks: Vec<_> = work.chunks(chunk_size).collect();
    let replay_input_ref = &replay_input;
    let (mut candidates, skipped) = std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .iter()
            .map(|chunk| {
                scope.spawn(move || {
                    evaluate_goal_search_chunk(input, replay_input_ref, split_at_ns, *chunk)
                })
            })
            .collect();
        let mut candidates = Vec::new();
        let mut skipped = Vec::new();
        for handle in handles {
            let (mut chunk_candidates, mut chunk_skipped) = handle
                .join()
                .map_err(|_| "a goal-search worker panicked".to_string())??;
            candidates.append(&mut chunk_candidates);
            skipped.append(&mut chunk_skipped);
        }
        Ok::<_, String>((candidates, skipped))
    })?;

    candidates.sort_by(compare_goal_candidates);

    Ok(GoalSearchResult {
        split_at_ns,
        candidates,
        skipped,
    })
}

/// What `threshold` calls exist in a document, with the condition that holds
/// each.
///
/// The document is already validated, so every condition parses; a parse
/// failure here is unreachable and reported as an empty list rather than a
/// panic -- a sweep of a document the platform cannot re-read is a skip, not
/// a 500.
#[must_use]
pub fn find_thresholds(document: &StrategyDocument) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    for (path, conditional) in document.all_conditions() {
        let expr = match strategy_dsl::Expr::parse_checked(&conditional.condition) {
            Ok(expr) => expr,
            // Unreachable for a validated document; skip, do not panic.
            Err(_) => continue,
        };
        collect_thresholds(&expr, &path, &mut out);
    }
    out
}

fn collect_thresholds(expr: &strategy_dsl::Expr, path: &str, out: &mut Vec<(String, f64)>) {
    use strategy_dsl::Expr;
    match expr {
        Expr::Call { func, args } if *func == strategy_dsl::Func::Threshold => {
            if let Some(Expr::Literal(strategy_dsl::Value::Num(value))) = args.first() {
                out.push((path.to_string(), *value));
            }
        }
        Expr::Call { args, .. } => {
            for arg in args {
                collect_thresholds(arg, path, out);
            }
        }
        Expr::Not(inner) => collect_thresholds(inner, path, out),
        Expr::And(a, b) | Expr::Or(a, b) => {
            collect_thresholds(a, path, out);
            collect_thresholds(b, path, out);
        }
        Expr::Compare { lhs, rhs, .. } => {
            collect_thresholds(lhs, path, out);
            collect_thresholds(rhs, path, out);
        }
        Expr::Literal(_) | Expr::Field(_) | Expr::Concept { .. } => {}
    }
}

/// Replace every `threshold(n)` in one condition string with `threshold(v)`.
///
/// The condition grammar keeps `threshold(...)` a plain function call with one
/// numeric literal, so a regex over the token shape is safe in a way a regex
/// over the whole YAML would not be: a number cannot appear between the
/// `threshold(` and its `)` other than as the argument itself.
#[must_use]
fn rewrite_condition(condition: &str, value: f64) -> String {
    let needle = "threshold(";
    let mut out = String::with_capacity(condition.len() + 8);
    let mut rest = condition;
    while let Some(start) = rest.find(needle) {
        out.push_str(&rest[..start + needle.len()]);
        rest = &rest[start + needle.len()..];
        // The argument runs to the next `)` -- a bare number has none inside.
        match rest.find(')') {
            Some(end) => {
                out.push_str(&format!("{value}"));
                rest = &rest[end..];
            }
            None => {
                // Malformed past repair; the original tail comes back and the
                // validator refuses it, which is the contract.
                out.push_str(rest);
                return out;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Rewrite one threshold in the serialized strategy document.
///
/// Stored strategies reach this module as JSON. Traverse only declared
/// condition fields and in `all_conditions()` order, rather than relying on
/// JSON object key order or matching text in metadata.
#[must_use]
pub fn rewrite_nth_threshold(source: &str, nth: usize, value: f64) -> Result<String, String> {
    let mut document: serde_json::Value = serde_json::from_str(source)
        .map_err(|error| format!("strategy source is not serialized JSON: {error}"))?;
    let mut seen = 0usize;
    rewrite_thresholds_in_conditions(
        document
            .get_mut("entry")
            .and_then(|entry| entry.get_mut("all_of")),
        nth,
        value,
        &mut seen,
    );
    rewrite_thresholds_in_conditions(
        document
            .get_mut("entry")
            .and_then(|entry| entry.get_mut("any_of")),
        nth,
        value,
        &mut seen,
    );
    rewrite_thresholds_in_conditions(document.get_mut("invalidation"), nth, value, &mut seen);
    rewrite_thresholds_in_conditions(
        document
            .get_mut("exit")
            .and_then(|exit| exit.get_mut("all_of")),
        nth,
        value,
        &mut seen,
    );
    rewrite_thresholds_in_conditions(
        document
            .get_mut("exit")
            .and_then(|exit| exit.get_mut("any_of")),
        nth,
        value,
        &mut seen,
    );
    if seen <= nth {
        return Err(format!(
            "threshold occurrence {nth} was not found in strategy conditions"
        ));
    }
    serde_json::to_string(&document)
        .map_err(|error| format!("rewritten strategy could not be serialized: {error}"))
}

fn rewrite_thresholds_in_conditions(
    conditions: Option<&mut serde_json::Value>,
    nth: usize,
    value: f64,
    seen: &mut usize,
) {
    let Some(serde_json::Value::Array(conditions)) = conditions else {
        return;
    };
    for conditional in conditions {
        let Some(condition) = conditional
            .get_mut("condition")
            .and_then(|condition| condition.as_str().map(str::to_owned))
        else {
            continue;
        };
        let rewritten = rewrite_nth_threshold_in_condition(&condition, nth, value, seen);
        if let Some(condition) = conditional.get_mut("condition") {
            *condition = serde_json::Value::String(rewritten);
        }
    }
}

fn rewrite_nth_threshold_in_condition(
    source: &str,
    nth: usize,
    value: f64,
    seen: &mut usize,
) -> String {
    let needle = "threshold(";
    let mut out = String::with_capacity(source.len() + 8);
    let mut rest = source;
    while let Some(start) = rest.find(needle) {
        let head = start + needle.len();
        out.push_str(&rest[..head]);
        rest = &rest[head..];
        let Some(end) = rest.find(')') else {
            out.push_str(rest);
            return out;
        };
        if *seen == nth {
            out.push_str(&format!("{value}"));
        } else {
            out.push_str(&rest[..end]);
        }
        rest = &rest[end..];
        *seen += 1;
    }
    out.push_str(rest);
    out
}

/// Run the sweep: one replay per grid point per parameter, over one dataset.
///
/// # Errors
/// The per-variant failures are results, not errors; the only hard errors are
/// "the source does not parse at all" (which the caller validated before
/// handing it over, so this means the stored copy drifted) and shape problems
/// in the sweep input itself.
pub fn sweep(input: &SweepInput) -> Result<Vec<SweepResult>, String> {
    let base = strategy_dsl::parse_and_validate(&input.source)
        .map_err(|error| format!("the stored document does not parse: {error}"))?;
    let base_document = base.document();
    let thresholds = find_thresholds(base_document);
    if thresholds.is_empty() {
        return Ok(Vec::new());
    }
    let count = thresholds.len().min(MAX_SWEEP_PARAMS);

    let mut results = Vec::with_capacity(count);
    for index in 0..count {
        let (condition, base_value) = &thresholds[index];
        let mut points = Vec::new();
        let mut skipped = Vec::new();
        for multiplier in GRID_MULTIPLIERS {
            let value = base_value * multiplier;
            let source = rewrite_nth_threshold(&input.source, index, value)?;
            let validated = match strategy_dsl::parse_and_validate(&source) {
                Ok(validated) => validated,
                Err(error) => {
                    skipped.push(format!("{multiplier}x ({value}): {error}"));
                    continue;
                }
            };
            let document = validated.document();
            let replay_input = ReplayInput::new(document, input.series.clone())
                .map_err(|error| format!("the sweep input was incomplete: {error}"))?;
            let mut engine = strategy_runtime::StrategyEngine::new(
                &validated,
                strategy_runtime::RuntimeConfig::default(),
            )
            .map_err(|error| format!("a swept variant is not runnable: {error}"))?;
            match run_backtest(
                &mut engine,
                &replay_input,
                &ReplayConfig {
                    symbol: input.symbol.clone(),
                    from: input.from_ns,
                    to: input.to_ns,
                    ..ReplayConfig::default()
                },
            ) {
                Ok(report) => points.push(SweepPoint {
                    multiplier,
                    value,
                    trades: report.total_trades,
                    win_rate: report.win_rate,
                    net_r: report.net_return_pct,
                    average_r: report.average_r,
                    max_drawdown_r: report.max_drawdown_pct,
                }),
                Err(error) => skipped.push(format!("{multiplier}x ({value}): {error}")),
            }
        }
        results.push(SweepResult {
            condition: condition.clone(),
            base_value: *base_value,
            points,
            skipped,
        });
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use analytics_core::types::{Candle, Timeframe};
    use std::collections::BTreeMap;

    const SAMPLE: &str = r#"
name: "Sweep probe"
version: "1.0"
kind: strategy
market: BTCUSDT
timeframes:
  entry: 5m
entry:
  all_of:
    - timeframe: entry
      condition: "delta > threshold(1500)"
risk:
  max_risk_pct: 1.0
  stop: {kind: below_recent_low, bars: 20}
invalidation:
  - timeframe: entry
    condition: "close_below(vwap)"
"#;

    #[test]
    fn rewriting_the_nth_threshold_touches_only_that_occurrence() {
        let source = serde_json::json!({
            "name": "threshold(1000)",
            "entry": {
                "all_of": [{"condition": "a > threshold(10)"}],
                "any_of": [{"condition": "b > threshold(20)"}]
            },
            "invalidation": [{"condition": "c > threshold(30)"}],
            "exit": {"all_of": [{"condition": "d > threshold(40)"}]}
        })
        .to_string();
        let rewritten: serde_json::Value =
            serde_json::from_str(&rewrite_nth_threshold(&source, 1, 99.0).unwrap())
                .expect("rewritten JSON");
        assert_eq!(rewritten["name"], "threshold(1000)");
        assert_eq!(
            rewritten["entry"]["all_of"][0]["condition"],
            "a > threshold(10)"
        );
        assert_eq!(
            rewritten["entry"]["any_of"][0]["condition"],
            "b > threshold(99)"
        );

        let rewritten: serde_json::Value =
            serde_json::from_str(&rewrite_nth_threshold(&source, 0, 5.0).unwrap())
                .expect("rewritten JSON");
        assert_eq!(
            rewritten["entry"]["all_of"][0]["condition"],
            "a > threshold(5)"
        );
        assert_eq!(
            rewritten["entry"]["any_of"][0]["condition"],
            "b > threshold(20)"
        );
        assert_eq!(
            rewritten["invalidation"][0]["condition"],
            "c > threshold(30)"
        );
        assert_eq!(
            rewritten["exit"]["all_of"][0]["condition"],
            "d > threshold(40)"
        );
        assert!(rewrite_nth_threshold(&source, 4, 1.0).is_err());
    }

    #[test]
    fn threshold_rewriting_uses_strategy_order_not_json_key_order() {
        let source = serde_json::json!({
            "entry": {"all_of": [{"condition": "a > threshold(10)"}]},
            "invalidation": [{"condition": "b > threshold(20)"}],
            "exit": {"all_of": [{"condition": "c > threshold(30)"}]}
        })
        .to_string();
        let rewritten: serde_json::Value =
            serde_json::from_str(&rewrite_nth_threshold(&source, 1, 99.0).unwrap())
                .expect("rewritten JSON");
        assert_eq!(
            rewritten["invalidation"][0]["condition"],
            "b > threshold(99)"
        );
        assert_eq!(
            rewritten["exit"]["all_of"][0]["condition"],
            "c > threshold(30)"
        );
    }

    #[test]
    fn the_sample_document_reports_its_one_threshold() {
        // Parsed through the DSL's own front door, which is what a sweep
        // caller uses -- the stored copy arrives as JSON, and this fixture is
        // the same YAML shape the generator writes.
        let validated = strategy_dsl::parse_and_validate(SAMPLE).expect("parses");
        let found = find_thresholds(validated.document());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "entry.all_of[0]");
        assert_eq!(found[0].1, 1500.0);
    }

    #[test]
    fn a_document_without_thresholds_sweeps_to_an_empty_table() {
        let validated = strategy_dsl::parse_and_validate(
            "name: t\nversion: \"1\"\nkind: indicator\nmarket: X\ntimeframes:\n  entry: 5m",
        )
        .expect("parses");
        assert!(find_thresholds(validated.document()).is_empty());
    }

    #[test]
    fn goal_search_scores_objectives_and_ranks_without_holdout_metrics() {
        let goals = SearchGoals {
            min_trades: Some(5),
            min_win_rate: Some(0.5),
            min_profit_factor: None,
            min_net_r: Some(1.0),
            max_drawdown_r: Some(4.0),
        };
        let passing = SearchMetrics {
            trades: 5,
            win_rate: 0.6,
            profit_factor: 1.2,
            net_r: 2.0,
            average_r: 0.4,
            max_drawdown_r: 3.0,
            sharpe_ratio: 0.5,
        };
        assert_eq!(passing.goals_met(goals), 4);

        let mut candidates = [
            GoalSearchCandidate {
                thresholds: Vec::new(),
                in_sample: passing,
                holdout: SearchMetrics {
                    net_r: -20.0,
                    ..passing
                },
                in_sample_goals_met: 4,
                holdout_goals_met: 0,
            },
            GoalSearchCandidate {
                thresholds: Vec::new(),
                in_sample: SearchMetrics {
                    net_r: 1.5,
                    ..passing
                },
                holdout: SearchMetrics {
                    net_r: 200.0,
                    ..passing
                },
                in_sample_goals_met: 4,
                holdout_goals_met: 4,
            },
        ];
        candidates.sort_by(compare_goal_candidates);
        assert_eq!(candidates[0].in_sample.net_r, 2.0);
        assert_eq!(candidates[0].holdout.net_r, -20.0);
    }

    #[test]
    fn parallel_goal_search_matches_single_worker_results() {
        let candles = (0..100)
            .map(|index| {
                let close = 100.0 + f64::from(index);
                Candle {
                    symbol: "T".into(),
                    timeframe: Timeframe::M1,
                    open_time: i64::from(index) * 60_000_000_000,
                    open: close,
                    high: close + 1.0,
                    low: close - 1.0,
                    close,
                    volume: 10.0,
                    buy_volume: 5.0,
                    sell_volume: 5.0,
                }
            })
            .collect();
        let validated = strategy_dsl::parse_and_validate(SAMPLE).expect("valid sample");
        let source =
            serde_json::to_string(validated.document()).expect("serialize sample document");
        let input = GoalSearchInput {
            source,
            symbol: "T".into(),
            from_ns: 0,
            to_ns: 100 * 60_000_000_000,
            in_sample_pct: 70,
            slippage_bps: 2.0,
            commission_bps: 4.0,
            goals: SearchGoals {
                min_trades: Some(0),
                ..SearchGoals::default()
            },
            series: BTreeMap::from([("entry".into(), candles)]),
        };
        let serial = goal_search_with_workers(&input, 1).expect("serial search");
        let parallel = goal_search_with_workers(&input, 3).expect("parallel search");
        assert_eq!(
            serde_json::to_value(parallel).expect("serialize parallel results"),
            serde_json::to_value(serial).expect("serialize serial results")
        );
    }
}
