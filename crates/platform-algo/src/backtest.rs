//! Deterministic self-backtest and strategy search for the platform algo.
//!
//! This module replays historical candles through the same slave/fusion/executor
//! pipeline used by the paper bot, without DB writes or live venue side effects.
//! It evaluates candidate slave selections + fusion/execution settings and can
//! rank them to find a winning edge on backtest data.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use analytics_core::types::{Candle, Timeframe};
use serde::{Deserialize, Serialize};

use crate::adapters;
use crate::config::{BotStatus, PlatformBotConfig, RiskLimits, SlaveSpec};
use crate::executor::{
    execute_paper_decision, manage_hedge_leg, OrderAction, PaperExecutionConfig, PriceBar,
};
use crate::fusion::{CategoryQuorum, CategoryWeights, FusionPolicy};
use crate::portfolio::{Portfolio, PositionLeg};
use crate::runner::run_slaves;
use crate::slave::SlaveReport;
use crate::{BotMode, TradeDecision};

/// Search objective for ranking candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BacktestObjective {
    /// Maximize net return % after costs.
    NetReturn,
    /// Maximize profit factor.
    ProfitFactor,
    /// Maximize net return / max drawdown (simple Calmar-like).
    CalmarLike,
    /// Maximize expectancy with drawdown penalty.
    #[default]
    EdgeScore,
}

/// Execution/risk overrides for a backtest candidate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestExecutionConfig {
    /// Starting capital.
    pub capital: f64,
    /// Paper execution assumptions.
    pub execution: PaperExecutionConfig,
    /// Risk limits.
    pub risk: RiskLimits,
}

impl Default for BacktestExecutionConfig {
    fn default() -> Self {
        Self {
            capital: 10_000.0,
            execution: PaperExecutionConfig::default(),
            risk: RiskLimits {
                symbol_cooldown_sec: 0,
                ..RiskLimits::default()
            },
        }
    }
}

/// One strategy candidate = slave selection + fusion + execution settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategyCandidate {
    /// Human label.
    pub name: String,
    /// Enabled slave IDs.
    pub slave_ids: Vec<String>,
    /// Fusion policy.
    pub fusion: FusionPolicy,
    /// Execution/risk config.
    pub execution: BacktestExecutionConfig,
}

/// Backtest request/config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestRequest {
    /// Symbols.
    pub symbols: Vec<String>,
    /// Ladder coarsest->finest.
    pub ladder: Vec<String>,
    /// Min completed candles per frame for observation.
    pub min_completed_candles: usize,
    /// Train fraction [0.1, 0.9] used for holdout split.
    pub train_fraction: f64,
    /// Objective for ranking.
    pub objective: BacktestObjective,
    /// Candidate to evaluate.
    pub candidate: StrategyCandidate,
}

impl Default for BacktestRequest {
    fn default() -> Self {
        Self {
            symbols: vec!["BTCUSDT".into()],
            ladder: vec!["4h".into(), "1h".into(), "15m".into(), "5m".into()],
            min_completed_candles: 30,
            train_fraction: 0.7,
            objective: BacktestObjective::EdgeScore,
            candidate: StrategyCandidate {
                name: "baseline".into(),
                slave_ids: crate::config::default_v1_slaves()
                    .into_iter()
                    .filter(|s| s.enabled)
                    .map(|s| s.id)
                    .collect(),
                fusion: FusionPolicy::default(),
                execution: BacktestExecutionConfig::default(),
            },
        }
    }
}

/// Aggregate performance metrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BacktestMetrics {
    /// Number of decision points evaluated.
    pub decisions: u64,
    /// BUY+SELL decisions.
    pub actionable_decisions: u64,
    /// Executed entry fills.
    pub entries: u64,
    /// Executed hedge-leg entry fills.
    #[serde(default)]
    pub hedge_entries: u64,
    /// Closed hedge-leg trades.
    #[serde(default)]
    pub hedge_trades: u64,
    /// Closed trades.
    pub closed_trades: u64,
    /// Winning closed trades.
    pub wins: u64,
    /// Losing closed trades.
    pub losses: u64,
    /// Gross profit.
    pub gross_profit: f64,
    /// Gross loss (negative).
    pub gross_loss: f64,
    /// Net realized PnL.
    pub net_pnl: f64,
    /// Net return percent on starting capital.
    pub net_return_pct: f64,
    /// Profit factor (gross_profit / abs(gross_loss)); 99 when no losses and profit.
    pub profit_factor: f64,
    /// Win rate percent.
    pub win_rate_pct: f64,
    /// Average trade PnL.
    pub avg_trade_pnl: f64,
    /// Expectancy (avg_trade_pnl / capital * 100).
    pub expectancy_pct: f64,
    /// Max equity drawdown percent.
    pub max_drawdown_pct: f64,
    /// Ending equity.
    pub ending_equity: f64,
    /// Objective score.
    pub objective_score: f64,
}

/// Full backtest report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestReport {
    /// Candidate.
    pub candidate: StrategyCandidate,
    /// Train metrics.
    pub train: BacktestMetrics,
    /// Holdout metrics.
    pub holdout: BacktestMetrics,
    /// Combined metrics (full period).
    pub combined: BacktestMetrics,
    /// Number of symbols.
    pub symbols: usize,
    /// Number of evaluated bars (decision points) total.
    pub bars_evaluated: u64,
    /// Warnings/limitations.
    pub warnings: Vec<String>,
}

/// Candidate search request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchRequest {
    /// Symbols.
    pub symbols: Vec<String>,
    /// Ladder.
    pub ladder: Vec<String>,
    /// Min completed candles.
    pub min_completed_candles: usize,
    /// Train fraction.
    pub train_fraction: f64,
    /// Objective.
    pub objective: BacktestObjective,
    /// Max candidates to evaluate.
    pub max_candidates: usize,
    /// Base execution config.
    pub execution: BacktestExecutionConfig,
    /// Optional slave universe; defaults to enabled default v1 slaves.
    pub slave_universe: Option<Vec<String>>,
}

impl Default for SearchRequest {
    fn default() -> Self {
        Self {
            symbols: vec!["BTCUSDT".into()],
            ladder: vec!["4h".into(), "1h".into(), "15m".into(), "5m".into()],
            min_completed_candles: 30,
            train_fraction: 0.7,
            objective: BacktestObjective::EdgeScore,
            max_candidates: 48,
            execution: BacktestExecutionConfig::default(),
            slave_universe: None,
        }
    }
}

/// Search response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchReport {
    /// Ranked candidates (best first).
    pub ranked: Vec<BacktestReport>,
    /// Evaluated count.
    pub evaluated: usize,
    /// Warnings.
    pub warnings: Vec<String>,
}

#[derive(Clone)]
struct SeriesBundle {
    symbol: String,
    series: Vec<(Timeframe, Vec<Candle>)>,
    primary_count: usize,
    finest: Timeframe,
    decision_points: Vec<i64>,
}

fn parse_tf(s: &str) -> Option<Timeframe> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1m" => Some(Timeframe::M1),
        "3m" => Some(Timeframe::M3),
        "5m" => Some(Timeframe::M5),
        "15m" => Some(Timeframe::M15),
        "30m" => Some(Timeframe::M30),
        "1h" => Some(Timeframe::H1),
        "2h" => Some(Timeframe::H2),
        "4h" => Some(Timeframe::H4),
        "6h" => Some(Timeframe::H6),
        "8h" => Some(Timeframe::H8),
        "12h" => Some(Timeframe::H12),
        "1d" => Some(Timeframe::D1),
        "3d" => Some(Timeframe::D3),
        "1w" => Some(Timeframe::W1),
        _ => None,
    }
}

fn tf_label(tf: Timeframe) -> &'static str {
    match tf {
        Timeframe::M1 => "1m",
        Timeframe::M3 => "3m",
        Timeframe::M5 => "5m",
        Timeframe::M15 => "15m",
        Timeframe::M30 => "30m",
        Timeframe::H1 => "1h",
        Timeframe::H2 => "2h",
        Timeframe::H4 => "4h",
        Timeframe::H6 => "6h",
        Timeframe::H8 => "8h",
        Timeframe::H12 => "12h",
        Timeframe::D1 => "1d",
        Timeframe::D3 => "3d",
        Timeframe::W1 => "1w",
    }
}

fn normalize_ladder(ladder: &[String]) -> Result<Vec<Timeframe>, String> {
    let mut out = Vec::new();
    for raw in ladder {
        let tf = parse_tf(raw).ok_or_else(|| format!("invalid timeframe: {raw}"))?;
        if !out.contains(&tf) {
            out.push(tf);
        }
    }
    if out.is_empty() {
        return Err("ladder is empty".into());
    }
    out.sort_by(|a, b| b.cmp(a)); // coarsest -> finest
    Ok(out)
}

fn build_bundle(
    symbol: &str,
    series: Vec<(Timeframe, Vec<Candle>)>,
    ladder: &[Timeframe],
    min_completed: usize,
) -> Result<SeriesBundle, String> {
    let mut map: BTreeMap<Timeframe, Vec<Candle>> = BTreeMap::new();
    for (tf, mut candles) in series {
        candles.sort_by_key(|c| c.open_time);
        candles.dedup_by_key(|c| c.open_time);
        map.insert(tf, candles);
    }
    let mut ordered = Vec::new();
    for tf in ladder {
        let candles = map.remove(tf).unwrap_or_default();
        ordered.push((*tf, candles));
    }
    let primary_count = ordered.len();
    // Auxiliary research frames are excluded from the configured observation.
    for (tf, candles) in map { ordered.push((tf, candles)); }
    let finest = *ladder.last().ok_or_else(|| "ladder empty".to_string())?;
    let finest_series = ordered
        .iter()
        .find(|(tf, _)| *tf == finest)
        .map(|(_, c)| c.as_slice())
        .unwrap_or(&[]);
    if finest_series.len() < min_completed + 2 {
        return Err(format!(
            "{symbol} has insufficient {} candles ({} < {})",
            tf_label(finest),
            finest_series.len(),
            min_completed + 2
        ));
    }
    let mut points = Vec::new();
    for c in finest_series.iter().skip(min_completed) {
        let close = c.open_time.saturating_add(finest.nanos());
        points.push(close);
    }
    if points.len() < 10 {
        return Err(format!("{symbol} has too few decision points"));
    }
    Ok(SeriesBundle {
        symbol: symbol.to_string(),
        series: ordered,
        primary_count,
        finest,
        decision_points: points,
    })
}

fn price_at_or_before(candles: &[Candle], as_of_ns: i64) -> Option<f64> {
    candles
        .iter()
        .filter(|c| c.open_time.saturating_add(c.timeframe.nanos()) <= as_of_ns)
        .next_back()
        .map(|c| c.close)
        .filter(|p| p.is_finite() && *p > 0.0)
}

fn bar_at_decision(candles: &[Candle], as_of_ns: i64, tf: Timeframe) -> Option<PriceBar> {
    let bar = candles
        .iter()
        .filter(|c| c.open_time.saturating_add(tf.nanos()) <= as_of_ns)
        .next_back()?;
    Some(PriceBar {
        open: bar.open,
        high: bar.high,
        low: bar.low,
        close: bar.close,
        bar_close_ns: bar.open_time.saturating_add(tf.nanos()),
    })
}

fn slave_specs_for(ids: &[String]) -> Vec<SlaveSpec> {
    let wanted: BTreeSet<String> = ids.iter().map(|s| s.trim().to_string()).collect();
    crate::config::default_v1_slaves()
        .into_iter()
        .map(|mut s| {
            let enabled = wanted.contains(&s.id);
            s.enabled = enabled;
            if !enabled {
                s.vote_eligible = false;
            } else if matches!(s.id.as_str(), "alchemist_msnr" | "apa_trading_physiology" | "flipping_markets") {
                s.vote_eligible = true;
            }
            s
        })
        .collect()
}

fn make_config(candidate: &StrategyCandidate, symbols: &[String], ladder: &[Timeframe]) -> PlatformBotConfig {
    let mut cfg = PlatformBotConfig::paper_v1("backtest", "binance", symbols.to_vec());
    cfg.mode = BotMode::Paper;
    cfg.status = BotStatus::Active;
    cfg.kill_switch = false;
    cfg.capital = candidate.execution.capital;
    cfg.risk = candidate.execution.risk.clone();
    cfg.ladder = ladder.iter().map(|tf| tf_label(*tf).to_string()).collect();
    cfg.slaves = slave_specs_for(&candidate.slave_ids);
    cfg.fusion = candidate.fusion;
    cfg
}

fn metrics_from_trades(
    trades: &[crate::portfolio::ClosedTrade],
    capital: f64,
    ending_equity: f64,
    decisions: u64,
    actionable: u64,
    entries: u64,
    hedge_entries: u64,
    equity_curve: &[f64],
    objective: BacktestObjective,
) -> BacktestMetrics {
    let mut gross_profit = 0.0;
    let mut gross_loss = 0.0;
    let mut wins = 0u64;
    let mut losses = 0u64;
    for t in trades {
        if t.realized_pnl >= 0.0 {
            gross_profit += t.realized_pnl;
            wins += 1;
        } else {
            gross_loss += t.realized_pnl;
            losses += 1;
        }
    }
    let net_pnl = gross_profit + gross_loss;
    let closed_trades = trades.len() as u64;
    let hedge_trades = trades
        .iter()
        .filter(|t| t.leg == PositionLeg::Hedge)
        .count() as u64;
    let net_return_pct = if capital > 0.0 { net_pnl / capital * 100.0 } else { 0.0 };
    let profit_factor = if gross_loss < 0.0 {
        gross_profit / gross_loss.abs()
    } else if gross_profit > 0.0 {
        99.0
    } else {
        0.0
    };
    let win_rate_pct = if closed_trades > 0 { wins as f64 / closed_trades as f64 * 100.0 } else { 0.0 };
    let avg_trade_pnl = if closed_trades > 0 { net_pnl / closed_trades as f64 } else { 0.0 };
    let expectancy_pct = if capital > 0.0 { avg_trade_pnl / capital * 100.0 } else { 0.0 };

    let mut peak = capital;
    let mut max_dd = 0.0;
    for &eq in equity_curve {
        if eq > peak {
            peak = eq;
        }
        if peak > 0.0 {
            let dd = (peak - eq) / peak * 100.0;
            if dd > max_dd {
                max_dd = dd;
            }
        }
    }
    let objective_score = match objective {
        BacktestObjective::NetReturn => net_return_pct,
        BacktestObjective::ProfitFactor => profit_factor - (max_dd / 100.0),
        BacktestObjective::CalmarLike => {
            if max_dd > 0.01 {
                net_return_pct / max_dd
            } else {
                net_return_pct
            }
        }
        BacktestObjective::EdgeScore => net_return_pct - (max_dd * 0.7) + (win_rate_pct - 50.0) * 0.05,
    };

    BacktestMetrics {
        decisions,
        actionable_decisions: actionable,
        entries,
        hedge_entries,
        hedge_trades,
        closed_trades,
        wins,
        losses,
        gross_profit,
        gross_loss,
        net_pnl,
        net_return_pct,
        profit_factor,
        win_rate_pct,
        avg_trade_pnl,
        expectancy_pct,
        max_drawdown_pct: max_dd,
        ending_equity,
        objective_score,
    }
}

/// Point-in-time neural predictions supplied by an isolated replay worker.
#[derive(Debug, Clone, Default)]
pub struct PortfolioNeuralReplay {
    /// Predictions keyed by symbol and decision timestamp.
    pub predictions: HashMap<(String, i64), serde_json::Value>,
    /// Allow screened neural predictions to vote in this paper replay.
    pub neural_vote: bool,
    /// Earliest verified availability of the pretrained Kronos checkpoint.
    pub kronos_available_from_ns: Option<i64>,
    /// Worker warnings retained in the portfolio report.
    pub warnings: Vec<String>,
}

fn compute_reports_for_all_slaves(
    bundles: &[SeriesBundle],
    min_completed: usize,
    replay: Option<&PortfolioNeuralReplay>,
) -> HashMap<(String, i64), Vec<SlaveReport>> {
    // The no-op callback never cancels, so the error arm is unreachable here.
    compute_reports_for_all_slaves_with_progress(bundles, min_completed, replay, true, &mut |_, _| true)
        .unwrap_or_else(|_| HashMap::new())
}

fn compute_reports_for_all_slaves_with_progress(
    bundles: &[SeriesBundle],
    min_completed: usize,
    replay: Option<&PortfolioNeuralReplay>,
    include_apa: bool,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<HashMap<(String, i64), Vec<SlaveReport>>, String> {
    compute_reports_for_all_slaves_with_progress_and_slaves(
        bundles,
        min_completed,
        replay,
        include_apa,
        Vec::new(),
        Vec::new(),
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
fn compute_reports_for_all_slaves_with_progress_and_slaves(
    bundles: &[SeriesBundle],
    min_completed: usize,
    replay: Option<&PortfolioNeuralReplay>,
    include_apa: bool,
    extra_slaves: Vec<Box<dyn crate::runner::Slave>>,
    extra_specs: Vec<SlaveSpec>,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<HashMap<(String, i64), Vec<SlaveReport>>, String> {
    // Cache all slave reports for every symbol/decision point. This is the expensive step.
    // Context-only research slaves are excluded by default for backtest speed; they do not vote.
    let mut slaves = adapters::default_slaves();
    slaves.extend(extra_slaves);
    let mut all_specs: Vec<SlaveSpec> = crate::config::default_v1_slaves();
    for s in &mut all_specs {
        if s.id == "apa_trading_physiology" && !include_apa { s.enabled = false; s.vote_eligible = false; }
        if s.id == "flipping_markets" && !include_apa { s.enabled = false; s.vote_eligible = false; }
        if matches!(s.id.as_str(), "alchemist_msnr" | "apa_trading_physiology" | "flipping_markets") {
            // Paper replay evaluates the setup before a bot opts into its vote.
            s.vote_eligible = s.enabled;
        }
        if s.kind == crate::config::SlaveKind::Context {
            s.enabled = false;
            s.vote_eligible = false;
        }
        if s.id == "kronos" {
            s.enabled = replay.is_some_and(|r| r.kronos_available_from_ns.is_some());
            s.vote_eligible = s.enabled;
        }
        if s.id == "neural_research" {
            s.enabled = replay.is_some();
            s.vote_eligible = replay.is_some_and(|r| r.neural_vote);
        }
    }
    all_specs.extend(extra_specs);
    let mut cache = HashMap::new();
    let total_points: usize = bundles.iter().map(|b| b.decision_points.len()).sum();
    let mut done_points = 0usize;
    for bundle in bundles {
        for &as_of_ns in &bundle.decision_points {
            if !progress(done_points, total_points.max(1)) {
                return Err("search cancelled".into());
            }
            done_points += 1;
            // Raw slave inputs must also exclude forming candles whose final OHLC
            // values are unavailable at the decision timestamp.
            let series_at: Vec<(Timeframe, Vec<Candle>)> = bundle
                .series
                .iter()
                .map(|(tf, candles)| {
                    let filtered = candles
                        .iter()
                        .filter(|c| c.open_time.saturating_add(tf.nanos()) <= as_of_ns)
                        .cloned()
                        .collect::<Vec<_>>();
                    (*tf, filtered)
                })
                .collect();
            let observation = match analytics_core::multiscale::MultiTimeframeObservation::from_series(
                &bundle.symbol,
                as_of_ns,
                series_at[..bundle.primary_count].to_vec(),
                "platform-algo-backtest",
                min_completed.max(2),
            ) {
                Ok(o) => o,
                Err(_) => continue,
            };
            let ladder = observation.frames.iter().map(|f| f.timeframe.to_string()).collect::<Vec<_>>();
            let research = replay.and_then(|r| r.predictions.get(&(bundle.symbol.clone(), as_of_ns)))
                .map(|neural| crate::runner::ResearchInputs {
                    neural: Some(neural.clone()), ..Default::default()
                });
            let ctx = crate::runner::SlaveContext {
                symbol: &bundle.symbol,
                as_of_ns,
                ladder,
                observation: &observation,
                series: &series_at,
                trades_by_timeframe: &[],
                econ_events: &[],
                research: research.as_ref(),
            };
            let mut point_specs = all_specs.clone();
            if let Some(available) = replay.and_then(|r| r.kronos_available_from_ns) {
                if as_of_ns < available {
                    if let Some(spec) = point_specs.iter_mut().find(|s| s.id == "kronos") {
                        spec.enabled = false;
                        spec.vote_eligible = false;
                    }
                }
            }
            let reports = run_slaves(&slaves, &point_specs, &ctx);
            cache.insert((bundle.symbol.clone(), as_of_ns), reports);
        }
    }
    Ok(cache)
}

/// Run a deterministic backtest for one candidate over preloaded series.
///
/// `series_by_symbol` values must be candle series by timeframe. No live data is fetched.
/// The function uses completed candles only (`as_of_ns` = bar close) and never places live orders.
pub fn run_backtest(
    request: &BacktestRequest,
    series_by_symbol: &HashMap<String, Vec<(Timeframe, Vec<Candle>)>>,
) -> Result<BacktestReport, String> {
    run_backtest_with_neural(request, series_by_symbol, None)
}

/// Run a deterministic backtest for one candidate with runtime-registered
/// slaves added to the roster (see `adapters::dynamic`).
///
/// The candidate's `slave_ids` must contain the dynamic ids for their reports
/// to reach fusion.
pub fn run_backtest_with_slaves(
    request: &BacktestRequest,
    series_by_symbol: &HashMap<String, Vec<(Timeframe, Vec<Candle>)>>,
    extra_slaves: Vec<Box<dyn crate::runner::Slave>>,
    extra_specs: Vec<SlaveSpec>,
) -> Result<BacktestReport, String> {
    run_backtest_with_neural_and_slaves(request, series_by_symbol, None, extra_slaves, extra_specs)
}

/// Replay the complete paper portfolio with optional point-in-time neural evidence.
pub fn run_backtest_with_neural(
    request: &BacktestRequest,
    series_by_symbol: &HashMap<String, Vec<(Timeframe, Vec<Candle>)>>,
    replay: Option<&PortfolioNeuralReplay>,
) -> Result<BacktestReport, String> {
    run_backtest_with_neural_and_slaves(request, series_by_symbol, replay, Vec::new(), Vec::new())
}

/// The same replay with runtime-registered slaves added to the roster.
pub fn run_backtest_with_neural_and_slaves(
    request: &BacktestRequest,
    series_by_symbol: &HashMap<String, Vec<(Timeframe, Vec<Candle>)>>,
    replay: Option<&PortfolioNeuralReplay>,
    extra_slaves: Vec<Box<dyn crate::runner::Slave>>,
    extra_specs: Vec<SlaveSpec>,
) -> Result<BacktestReport, String> {
    let ladder = normalize_ladder(&request.ladder)?;
    let min_completed = request.min_completed_candles.clamp(5, 500);
    let mut warnings = replay.map_or_else(Vec::new, |r| r.warnings.clone());
    let mut bundles = Vec::new();
    for symbol in &request.symbols {
        let sym = symbol.trim().to_uppercase();
        if sym.is_empty() {
            continue;
        }
        let Some(series) = series_by_symbol.get(&sym).or_else(|| series_by_symbol.get(symbol)) else {
            warnings.push(format!("{sym}: missing series, skipped"));
            continue;
        };
        match build_bundle(&sym, series.clone(), &ladder, min_completed) {
            Ok(b) => bundles.push(b),
            Err(e) => warnings.push(e),
        }
    }
    if bundles.is_empty() {
        return Err("no usable symbol series for backtest".into());
    }
    let include_apa = request.candidate.slave_ids.iter().any(|id| id == "apa_trading_physiology" || id == "flipping_markets");
    let report_cache = compute_reports_for_all_slaves_with_progress_and_slaves(&bundles, min_completed, replay,
        include_apa, extra_slaves, extra_specs, &mut |_, _| true)?;
    run_backtest_with_cache(request, &bundles, &report_cache, warnings)
}

fn run_backtest_with_cache(
    request: &BacktestRequest,
    bundles: &[SeriesBundle],
    report_cache: &HashMap<(String, i64), Vec<SlaveReport>>,
    warnings: Vec<String>,
) -> Result<BacktestReport, String> {
    let ladder = normalize_ladder(&request.ladder)?;
    let train_fraction = request.train_fraction.clamp(0.1, 0.9);

    let mut all_points: Vec<i64> = bundles
        .iter()
        .flat_map(|b| b.decision_points.iter().copied())
        .collect();
    all_points.sort();
    all_points.dedup();
    if all_points.len() < 20 {
        return Err("not enough decision points for backtest".into());
    }
    let split_idx = ((all_points.len() as f64) * train_fraction).round() as usize;
    let split_idx = split_idx.clamp(10, all_points.len().saturating_sub(5));
    let split_ns = all_points[split_idx];

    let symbols: Vec<String> = bundles.iter().map(|b| b.symbol.clone()).collect();
    let cfg = make_config(&request.candidate, &symbols, &ladder);

    let mut portfolio = Portfolio::new(request.candidate.execution.capital);
    let mut decisions_total = 0u64;
    let mut actionable = 0u64;
    let mut entries = 0u64;
    let mut train_equity: Vec<f64> = vec![request.candidate.execution.capital];
    let mut holdout_equity: Vec<f64> = Vec::new();
    let mut holdout_closed_start = 0usize;
    let mut train_decisions = 0u64;
    let mut holdout_decisions = 0u64;
    let mut train_actionable = 0u64;
    let mut holdout_actionable = 0u64;
    let mut train_entries = 0u64;
    let mut holdout_entries = 0u64;
    let mut hedge_entries_total = 0u64;
    let mut train_hedge_entries = 0u64;
    let mut holdout_hedge_entries = 0u64;
    let mut crossed_split = false;

    let mut timeline: Vec<(i64, usize)> = Vec::new();
    for (bi, b) in bundles.iter().enumerate() {
        for &p in &b.decision_points {
            timeline.push((p, bi));
        }
    }
    timeline.sort_by_key(|(t, i)| (*t, *i));

    for (as_of_ns, bi) in timeline {
        let bundle = &bundles[bi];
        let Some(reports) = report_cache.get(&(bundle.symbol.clone(), as_of_ns)) else {
            continue;
        };
        let selected: BTreeSet<String> = request.candidate.slave_ids.iter().cloned().collect();
        let filtered: Vec<SlaveReport> = reports
            .iter()
            .filter(|r| selected.contains(&r.slave_id))
            .cloned()
            .collect();
        if filtered.is_empty() {
            continue;
        }
        let decision = crate::fusion::fuse_reports(&bundle.symbol, as_of_ns, &filtered, request.candidate.fusion, false);

        let finest_candles = bundle
            .series
            .iter()
            .find(|(tf, _)| *tf == bundle.finest)
            .map(|(_, c)| c.as_slice())
            .unwrap_or(&[]);
        let Some(bar) = bar_at_decision(finest_candles, as_of_ns, bundle.finest) else {
            continue;
        };

        let outcome = execute_paper_decision(
            &mut portfolio,
            &cfg,
            &request.candidate.execution.execution,
            "backtest",
            &decision,
            &bar,
            as_of_ns,
        );
        // The hedge rule runs on the same bar, after the primary decision, so
        // a hedged candidate is evaluated exactly like the live paper loop.
        let hedge_outcome = manage_hedge_leg(
            &mut portfolio,
            &cfg,
            &request.candidate.execution.execution,
            "backtest",
            &bundle.symbol,
            &bar,
            as_of_ns,
        );
        decisions_total += 1;
        let is_actionable = matches!(decision.decision, TradeDecision::Buy | TradeDecision::Sell);
        if is_actionable {
            actionable += 1;
        }
        let is_entry = outcome.orders.iter().any(|o| o.action == OrderAction::Entry);
        if is_entry {
            entries += 1;
        }
        let is_hedge_entry = hedge_outcome
            .orders
            .iter()
            .any(|o| o.action == OrderAction::Entry);
        if is_hedge_entry {
            hedge_entries_total += 1;
        }

        let mut prices = HashMap::new();
        for b in bundles {
            let fine = b
                .series
                .iter()
                .find(|(tf, _)| *tf == b.finest)
                .map(|(_, c)| c.as_slice())
                .unwrap_or(&[]);
            if let Some(px) = price_at_or_before(fine, as_of_ns) {
                prices.insert(b.symbol.clone(), px);
            }
        }
        let eq = portfolio.equity(&prices);

        if as_of_ns < split_ns {
            train_decisions += 1;
            if is_actionable {
                train_actionable += 1;
            }
            if is_entry {
                train_entries += 1;
            }
            if is_hedge_entry {
                train_hedge_entries += 1;
            }
            train_equity.push(eq);
        } else {
            if !crossed_split {
                holdout_closed_start = portfolio.closed_trades().len();
                holdout_equity.push(*train_equity.last().unwrap_or(&request.candidate.execution.capital));
                crossed_split = true;
            }
            holdout_decisions += 1;
            if is_actionable {
                holdout_actionable += 1;
            }
            if is_entry {
                holdout_entries += 1;
            }
            if is_hedge_entry {
                holdout_hedge_entries += 1;
            }
            holdout_equity.push(eq);
        }
    }

    let mut final_prices = HashMap::new();
    let final_ns = all_points.last().copied().unwrap_or(0);
    for b in bundles {
        let fine = b
            .series
            .iter()
            .find(|(tf, _)| *tf == b.finest)
            .map(|(_, c)| c.as_slice())
            .unwrap_or(&[]);
        if let Some(px) = price_at_or_before(fine, final_ns) {
            final_prices.insert(b.symbol.clone(), px);
        }
    }
    let open_symbols: Vec<String> = portfolio.open_positions().iter().map(|p| p.symbol.clone()).collect();
    for sym in open_symbols {
        if let Some(px) = final_prices.get(&sym).copied() {
            let _ = portfolio.close_symbol_at(&sym, px, 0.0, final_ns, "backtest_end_liquidation");
        }
    }
    let final_eq = portfolio.equity(&HashMap::new());
    if !holdout_equity.is_empty() {
        if let Some(last) = holdout_equity.last_mut() {
            *last = final_eq;
        }
    } else if let Some(last) = train_equity.last_mut() {
        *last = final_eq;
    }

    let all_closed = portfolio.closed_trades().to_vec();
    let (train_closed, holdout_closed): (Vec<_>, Vec<_>) = if crossed_split {
        (
            all_closed.iter().take(holdout_closed_start).cloned().collect(),
            all_closed.iter().skip(holdout_closed_start).cloned().collect(),
        )
    } else {
        (all_closed.clone(), Vec::new())
    };

    let train_end_eq = train_equity.last().copied().unwrap_or(request.candidate.execution.capital);
    let train_start_capital = request.candidate.execution.capital;
    let holdout_start = if crossed_split {
        train_end_eq - holdout_closed.iter().map(|t| t.realized_pnl).sum::<f64>()
    } else {
        train_end_eq
    };

    let train = metrics_from_trades(&train_closed, train_start_capital, train_end_eq, train_decisions, train_actionable, train_entries, train_hedge_entries, &train_equity, request.objective);
    let holdout = metrics_from_trades(&holdout_closed, holdout_start.max(1.0), final_eq, holdout_decisions, holdout_actionable, holdout_entries, holdout_hedge_entries, &holdout_equity, request.objective);
    let combined = metrics_from_trades(&all_closed, train_start_capital, final_eq, decisions_total, actionable, entries, hedge_entries_total, &{
        let mut v = train_equity.clone();
        if crossed_split {
            v.extend(holdout_equity.iter().skip(1).cloned());
        }
        v
    }, request.objective);

    Ok(BacktestReport {
        candidate: request.candidate.clone(),
        train,
        holdout,
        combined,
        symbols: bundles.len(),
        bars_evaluated: decisions_total,
        warnings,
    })
}

/// Generate deterministic candidate variants for search.
pub fn generate_candidates(base: &SearchRequest) -> Vec<StrategyCandidate> {
    let universe: Vec<String> = base.slave_universe.clone().unwrap_or_else(|| {
        crate::config::default_v1_slaves().into_iter()
            .filter(|s| s.enabled && (s.vote_eligible || s.id == "apa_trading_physiology" || s.id == "flipping_markets"))
            .map(|s| s.id).collect()
    });
    let mut out: Vec<StrategyCandidate> = Vec::new();
    let mut push = |c: StrategyCandidate| {
        if !out.iter().any(|x| x.slave_ids == c.slave_ids && x.fusion == c.fusion && x.execution == c.execution) {
            out.push(c);
        }
    };

    let mk = |name: &str, ids: Vec<String>, fusion: FusionPolicy, exec: BacktestExecutionConfig| StrategyCandidate {
        name: name.to_string(),
        slave_ids: ids,
        fusion,
        execution: exec,
    };

    let base_exec = base.execution.clone();
    let default_fusion = FusionPolicy::default();

    push(mk("all_slaves_default", universe.clone(), default_fusion, base_exec.clone()));

    let by_cat = |prefixes: &[&str]| -> Vec<String> {
        universe
            .iter()
            .filter(|id| prefixes.iter().any(|p| id.starts_with(p) || **id == **p))
            .cloned()
            .collect()
    };
    let models = by_cat(&["structure", "hidden_state", "bayesian", "volatility", "information", "change_point", "statistical", "markov_hierarchy", "heatmap_confluence", "scanner_setup"]);
    let concepts = by_cat(&["concept_"]);
    let orderflow = by_cat(&["orderflow_", "liquidity_"]);
    let model_concept: Vec<String> = models.iter().cloned().chain(concepts.iter().cloned()).collect();
    let model_orderflow: Vec<String> = models.iter().cloned().chain(orderflow.iter().cloned()).collect();
    let concept_orderflow: Vec<String> = concepts.iter().cloned().chain(orderflow.iter().cloned()).collect();
    for (name, ids) in [
        ("models_only", models.clone()),
        ("concepts_only", concepts.clone()),
        ("orderflow_only", orderflow.clone()),
        ("model_concept", model_concept.clone()),
        ("model_orderflow", model_orderflow.clone()),
        ("concept_orderflow", concept_orderflow.clone()),
    ] {
        if ids.len() >= 2 {
            push(mk(name, ids, default_fusion, base_exec.clone()));
        }
    }

    for threshold in [0.20, 0.35, 0.50, 0.65] {
        let mut f = default_fusion;
        f.threshold = threshold;
        push(mk(&format!("all_thr_{threshold}"), universe.clone(), f, base_exec.clone()));
    }
    for min_voting in [1usize, 2, 3, 5] {
        let mut f = default_fusion;
        f.min_voting_sources = min_voting;
        push(mk(&format!("all_quorum_{min_voting}"), universe.clone(), f, base_exec.clone()));
    }
    for (name, require_ltf, min_str) in [("all_no_ltf_trigger", false, 0.15), ("all_ltf_strict", true, 0.30), ("all_ltf_loose", true, 0.05)] {
        let mut f = default_fusion;
        f.require_ltf_trigger = require_ltf;
        f.min_ltf_trigger_strength = min_str;
        push(mk(name, universe.clone(), f, base_exec.clone()));
    }

    let mut w_concept_heavy = default_fusion;
    w_concept_heavy.weights = CategoryWeights { model: 0.8, concept: 1.3, setup: 0.6, orderflow: 0.8 };
    push(mk("all_concept_heavy", universe.clone(), w_concept_heavy, base_exec.clone()));
    let mut w_orderflow_heavy = default_fusion;
    w_orderflow_heavy.weights = CategoryWeights { model: 0.8, concept: 0.7, setup: 0.6, orderflow: 1.5 };
    push(mk("all_orderflow_heavy", universe.clone(), w_orderflow_heavy, base_exec.clone()));
    let mut w_model_heavy = default_fusion;
    w_model_heavy.weights = CategoryWeights { model: 1.4, concept: 0.7, setup: 0.7, orderflow: 0.8 };
    push(mk("all_model_heavy", universe.clone(), w_model_heavy, base_exec.clone()));

    for (name, stop, target) in [("tight_bracket", 0.5, 1.0), ("wide_bracket", 1.5, 3.0), ("trend_bracket", 1.0, 3.0)] {
        let mut e = base_exec.clone();
        e.execution.default_stop_pct = stop;
        e.execution.default_target_pct = target;
        push(mk(name, universe.clone(), default_fusion, e));
    }
    for (name, cooldown) in [("cooldown_0", 0u64), ("cooldown_300", 300), ("cooldown_900", 900)] {
        let mut e = base_exec.clone();
        e.risk.symbol_cooldown_sec = cooldown;
        push(mk(name, universe.clone(), default_fusion, e));
    }

    for id in &universe {
        let mut f = default_fusion;
        f.min_voting_sources = 1;
        f.quorum = CategoryQuorum { model: 0, concept: 0, orderflow: 0 };
        f.require_ltf_trigger = false;
        push(mk(&format!("solo_{id}"), vec![id.clone()], f, base_exec.clone()));
    }
    for id in &concepts {
        let mut ids = models.clone();
        ids.push(id.clone());
        let mut f = default_fusion;
        f.quorum = CategoryQuorum { model: 1, concept: 0, orderflow: 0 };
        push(mk(&format!("models_plus_{id}"), ids, f, base_exec.clone()));
    }

    if out.len() > base.max_candidates.max(1) {
        out.truncate(base.max_candidates.max(1));
    }
    out
}

/// Run a deterministic search over generated candidates.
pub fn run_search(
    request: &SearchRequest,
    series_by_symbol: &HashMap<String, Vec<(Timeframe, Vec<Candle>)>>,
) -> Result<SearchReport, String> {
    run_search_with_progress(request, series_by_symbol, &mut |_, _, _| true)
}

/// Run a deterministic search and report progress as `(phase, done, total)`.
///
/// `phase` is `"preparing_reports"` while the shared slave reports are built
/// (one per symbol decision point -- the expensive step) and
/// `"evaluating_candidates"` while candidate strategies are backtested.
/// Returning `false` from the callback cancels the search.
pub fn run_search_with_progress(
    request: &SearchRequest,
    series_by_symbol: &HashMap<String, Vec<(Timeframe, Vec<Candle>)>>,
    progress: &mut dyn FnMut(&'static str, usize, usize) -> bool,
) -> Result<SearchReport, String> {
    let candidates = generate_candidates(request);
    let total_candidates = candidates.len();
    let ladder = normalize_ladder(&request.ladder)?;
    let min_completed = request.min_completed_candles.clamp(5, 500);
    let mut bundles = Vec::new();
    let mut warnings = Vec::new();
    for symbol in &request.symbols {
        let sym = symbol.trim().to_uppercase();
        if sym.is_empty() { continue; }
        let Some(series) = series_by_symbol.get(&sym).or_else(|| series_by_symbol.get(symbol)) else {
            warnings.push(format!("{sym}: missing series, skipped"));
            continue;
        };
        match build_bundle(&sym, series.clone(), &ladder, min_completed) {
            Ok(b) => bundles.push(b),
            Err(e) => warnings.push(e),
        }
    }
    if bundles.is_empty() {
        return Err("no usable symbol series for backtest".into());
    }
    if !progress("preparing_reports", 0, 1) {
        return Err("search cancelled".into());
    }
    let report_cache =
        compute_reports_for_all_slaves_with_progress(&bundles, min_completed, None,
            candidates.iter().any(|c| c.slave_ids.iter().any(|id| id == "apa_trading_physiology" || id == "flipping_markets")), &mut |done, total| {
            progress("preparing_reports", done, total)
        })?;

    let mut ranked = Vec::new();
    for (idx, candidate) in candidates.into_iter().enumerate() {
        if !progress("evaluating_candidates", idx, total_candidates.max(1)) {
            return Err("search cancelled".into());
        }
        let req = BacktestRequest {
            symbols: request.symbols.clone(),
            ladder: request.ladder.clone(),
            min_completed_candles: request.min_completed_candles,
            train_fraction: request.train_fraction,
            objective: request.objective,
            candidate: candidate.clone(),
        };
        match run_backtest_with_cache(&req, &bundles, &report_cache, warnings.clone()) {
            Ok(report) => ranked.push(report),
            Err(e) => warnings.push(format!("{}: {}", candidate.name, e)),
        }
    }
    if !progress("evaluating_candidates", total_candidates, total_candidates.max(1)) {
        return Err("search cancelled".into());
    }
    ranked.sort_by(|a, b| {
        b.combined
            .objective_score
            .partial_cmp(&a.combined.objective_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.holdout
                    .objective_score
                    .partial_cmp(&a.holdout.objective_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    let evaluated = ranked.len();
    Ok(SearchReport { ranked, evaluated, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(symbol: &str, tf: Timeframe, n: usize, start: i64, step: i64, drift: f64) -> Vec<Candle> {
        (0..n)
            .map(|i| {
                let base = 100.0 + (i as f64) * drift;
                let wiggle = ((i % 7) as f64 - 3.0) * 0.2;
                let open = base + wiggle;
                let close = base + drift * 0.6 + wiggle * 0.1;
                let high = open.max(close) + 0.5;
                let low = open.min(close) - 0.5;
                Candle {
                    symbol: symbol.into(),
                    timeframe: tf,
                    open_time: start + (i as i64) * step,
                    open,
                    high,
                    low,
                    close,
                    volume: 1000.0,
                    buy_volume: 600.0,
                    sell_volume: 400.0,
                }
            })
            .collect()
    }

    fn sample_series() -> HashMap<String, Vec<(Timeframe, Vec<Candle>)>> {
        let symbol = "BTCUSDT".to_string();
        let t0 = 1_700_000_000_000_000_000i64;
        let m5 = 300_000_000_000i64;
        let end = t0 + 80 * m5;
        let mut map = HashMap::new();
        map.insert(
            symbol.clone(),
            vec![
                (Timeframe::H4, series(&symbol, Timeframe::H4, 40, end - 40 * 4 * 3600_000_000_000, 4 * 3600_000_000_000, 0.2)),
                (Timeframe::H1, series(&symbol, Timeframe::H1, 50, end - 50 * 3600_000_000_000, 3600_000_000_000, 0.05)),
                (Timeframe::M15, series(&symbol, Timeframe::M15, 60, end - 60 * 15 * 60_000_000_000, 15 * 60_000_000_000, 0.01)),
                (Timeframe::M5, series(&symbol, Timeframe::M5, 80, t0, m5, 0.003)),
            ],
        );
        map
    }

    #[test]
    fn backtest_runs_deterministically() {
        let series = sample_series();
        let req = BacktestRequest::default();
        let a = run_backtest(&req, &series).expect("backtest");
        let b = run_backtest(&req, &series).expect("backtest");
        assert_eq!(a.combined.net_pnl, b.combined.net_pnl);
        assert_eq!(a.bars_evaluated, b.bars_evaluated);
        assert!(a.bars_evaluated > 0);
    }

    #[test]
    fn portfolio_replay_uses_only_timestamped_neural_evidence() {
        let series = sample_series().remove("BTCUSDT").unwrap();
        let bundle = build_bundle("BTCUSDT", series, &[Timeframe::M5], 30).unwrap();
        let first = bundle.decision_points[0];
        let mut replay = PortfolioNeuralReplay {
            neural_vote: true,
            kronos_available_from_ns: Some(i64::MAX),
            ..Default::default()
        };
        replay.predictions.insert(("BTCUSDT".into(), first), serde_json::json!({"models":[{
            "timeframe":"5m", "trained_at_ns":first - 1, "holdout_accuracy":0.6,
            "holdout_windows":50, "probability_up":0.8
        }]}));
        let reports = compute_reports_for_all_slaves(&[bundle], 30, Some(&replay));
        let first_reports = &reports[&("BTCUSDT".into(), first)];
        assert!(first_reports.iter().any(|r| r.slave_id == "neural_research" && r.vote_eligible));
        assert!(!first_reports.iter().any(|r| r.slave_id == "kronos"));
        assert!(reports.iter().filter(|((_, t), _)| *t != first).all(|(_, rows)|
            !rows.iter().any(|r| r.slave_id == "neural_research" && r.vote_eligible)));
    }

    #[test]
    fn search_returns_ranked_candidates() {
        let series = sample_series();
        let req = SearchRequest {
            max_candidates: 6,
            ..SearchRequest::default()
        };
        let report = run_search(&req, &series).expect("search");
        assert!(report.evaluated > 0);
        assert!(!report.ranked.is_empty());
        for w in report.ranked.windows(2) {
            assert!(w[0].combined.objective_score >= w[1].combined.objective_score);
        }
    }
}
