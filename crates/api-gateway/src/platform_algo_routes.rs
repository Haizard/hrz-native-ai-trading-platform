//! Platform-owned algo bot analysis and paper execution endpoints.
//!
//! Isolated from user bots: all persistence goes to `platform_algo_*` tables.

use std::collections::{HashMap, HashSet};

use analytics_core::types::Timeframe;
use axum::extract::State;
use axum::Json;
use serde::Deserialize;

use crate::error::ApiError;
use crate::extract::ApiQuery;
use crate::AppState;
use platform_algo::{
    analyze_symbol, execute_paper_decision, utc_day_start_ns, BotStatus, ExecutionOutcome,
    OpenPosition, PaperExecutionConfig, PlatformBotConfig, Portfolio, PositionSide, PriceBar,
    TradeDecision, DEFAULT_PAPER_CAPITAL,
};

fn decision_db_str(decision: TradeDecision) -> &'static str {
    match decision {
        TradeDecision::Buy => "BUY",
        TradeDecision::Sell => "SELL",
        TradeDecision::Wait => "WAIT",
        TradeDecision::NoTrade => "NO_TRADE",
    }
}

const PLATFORM_BOT_NAME: &str = "platform-master";

#[derive(Debug, Deserialize)]
pub struct AnalyzeQuery {
    pub symbol: String,
    /// Comma-separated ladder, coarsest->finest. Default: 4h,1h,15m,5m
    pub ladder: Option<String>,
    /// Bars per timeframe.
    pub lookback: Option<usize>,
}

fn parse_timeframe(s: &str) -> Option<Timeframe> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1m" => Some(Timeframe::M1),
        "3m" => Some(Timeframe::M3),
        "5m" => Some(Timeframe::M5),
        "15m" => Some(Timeframe::M15),
        "30m" => Some(Timeframe::M30),
        "1h" => Some(Timeframe::H1),
        "2h" => Some(Timeframe::H2),
        "4h" => Some(Timeframe::H4),
        "1d" | "1day" => Some(Timeframe::D1),
        "1w" => Some(Timeframe::W1),
        _ => None,
    }
}

fn parse_ladder(s: &str) -> Result<Vec<Timeframe>, ApiError> {
    let mut ladder = Vec::new();
    for part in s.split(',') {
        let tf = parse_timeframe(part).ok_or_else(|| {
            ApiError::bad_request("INVALID_TIMEFRAME", format!("invalid timeframe: {part}"))
        })?;
        ladder.push(tf);
    }
    if ladder.is_empty() {
        return Err(ApiError::bad_request("INVALID_LADDER", "ladder is empty"));
    }
    Ok(ladder)
}

async fn load_series(
    state: &AppState,
    symbol: &str,
    ladder: &[Timeframe],
    lookback: usize,
    now_ns: i64,
) -> Result<Vec<(Timeframe, Vec<analytics_core::types::Candle>)>, ApiError> {
    let mut series = Vec::new();
    for tf in ladder {
        let from = now_ns - (*tf as i64) * (lookback as i64) * 60_000_000_000i64;
        let window = state
            .windows
            .candles(symbol, *tf, from, now_ns)
            .await
            .map_err(|e| {
                ApiError::internal(format!(
                    "failed to load candles for {symbol} {tf:?}: {e}"
                ))
            })?;
        series.push((*tf, window.candles));
    }
    Ok(series)
}

fn env_paper_capital() -> f64 {
    std::env::var("PLATFORM_ALGO_PAPER_CAPITAL")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(DEFAULT_PAPER_CAPITAL)
}

fn exec_config_from_env() -> PaperExecutionConfig {
    let mut cfg = PaperExecutionConfig::default();
    if let Ok(v) = std::env::var("PLATFORM_ALGO_FEE_BPS") {
        if let Ok(parsed) = v.parse::<f64>() {
            if parsed.is_finite() && parsed >= 0.0 {
                cfg.fee_bps = parsed;
            }
        }
    }
    if let Ok(v) = std::env::var("PLATFORM_ALGO_SLIPPAGE_BPS") {
        if let Ok(parsed) = v.parse::<f64>() {
            if parsed.is_finite() && parsed >= 0.0 {
                cfg.slippage_bps = parsed;
            }
        }
    }
    cfg
}

fn config_from_row(
    row: &db::platform_algo::PlatformAlgoBotRow,
    symbols: Vec<String>,
) -> PlatformBotConfig {
    let mut cfg = PlatformBotConfig::paper_v1(row.name.clone(), row.venue.clone(), symbols);
    cfg.status = match row.status.as_str() {
        "active" => BotStatus::Active,
        "paused" => BotStatus::Paused,
        _ => BotStatus::Killed,
    };
    cfg.kill_switch = row.kill_switch;
    cfg.capital = if row.capital > 0.0 {
        row.capital
    } else {
        env_paper_capital()
    };
    cfg.risk.max_daily_loss_pct = row.max_daily_loss_pct;
    cfg.risk.max_position_pct = row.max_position_pct;
    cfg.risk.max_open_positions = row.max_open_positions.max(0) as u32;
    cfg.risk.symbol_cooldown_sec = row.symbol_cooldown_sec.max(0) as u64;
    cfg.cadence_sec = row.cadence_sec.max(60) as u64;
    cfg
}

async fn load_portfolio(
    database: &db::Database,
    bot_id: uuid::Uuid,
    capital: f64,
    symbols: &[String],
    now_ns: i64,
) -> Result<Portfolio, ApiError> {
    let rows = db::platform_algo::list_open_positions(database.pool(), bot_id)
        .await
        .map_err(|e| ApiError::internal(format!("load open positions failed: {e}")))?;
    let open_positions = rows
        .into_iter()
        .map(|row| OpenPosition {
            symbol: row.symbol,
            side: match row.side.as_str() {
                "short" => PositionSide::Short,
                _ => PositionSide::Long,
            },
            quantity: row.quantity,
            entry_price: row.entry_price,
            stop_loss: row.stop_loss.unwrap_or(0.0),
            take_profit: row.take_profit.unwrap_or(0.0),
            entry_fee: row.entry_fee,
            opened_at_ns: row.opened_at,
        })
        .collect();
    let realized_total = db::platform_algo::realized_pnl_total(database.pool(), bot_id)
        .await
        .unwrap_or(0.0);
    let realized_today = db::platform_algo::realized_pnl_since(
        database.pool(),
        bot_id,
        utc_day_start_ns(now_ns),
    )
    .await
    .unwrap_or(0.0);
    let mut last_trade = HashMap::new();
    for sym in symbols {
        if let Ok(Some(ns)) =
            db::platform_algo::last_filled_order_ns(database.pool(), bot_id, sym).await
        {
            last_trade.insert(sym.clone(), ns);
        }
    }
    let processed: HashSet<String> =
        db::platform_algo::recent_order_client_ids(database.pool(), bot_id, 1000)
            .await
            .unwrap_or_default()
            .into_iter()
            .collect();
    Ok(Portfolio::from_persisted(
        capital,
        open_positions,
        realized_total,
        realized_today,
        last_trade,
        processed,
    ))
}

async fn persist_execution(
    database: &db::Database,
    bot_id: uuid::Uuid,
    run_id: uuid::Uuid,
    decision_id: Option<uuid::Uuid>,
    outcome: &ExecutionOutcome,
) -> Result<usize, String> {
    let mut persisted = 0usize;
    for order in &outcome.orders {
        let order_id = db::platform_algo::insert_order(
            database.pool(),
            &db::platform_algo::NewPlatformOrder {
                bot_id,
                run_id: Some(run_id),
                decision_id,
                client_order_id: order.client_order_id.clone(),
                symbol: order.symbol.clone(),
                action: order.action.as_str().to_string(),
                side: order.side.as_str().to_string(),
                quantity: order.quantity,
                price: order.price,
                notional: order.notional,
                fee: order.fee,
                status: "filled".to_string(),
                reason: Some(order.reason.clone()),
                metadata: serde_json::json!({
                    "stop_loss": order.stop_loss,
                    "take_profit": order.take_profit,
                }),
                filled_at_ns: Some(order.filled_at_ns),
            },
        )
        .await
        .map_err(|e| format!("insert order failed: {e}"))?;
        let Some(order_id) = order_id else {
            // Idempotent replay: this client_order_id was already persisted.
            continue;
        };
        persisted += 1;
        match order.action {
            platform_algo::OrderAction::Entry => {
                if let Some(pos) = &outcome.opened {
                    db::platform_algo::insert_position(
                        database.pool(),
                        &db::platform_algo::NewPlatformPosition {
                            bot_id,
                            symbol: pos.symbol.clone(),
                            side: pos.side.as_str().to_string(),
                            quantity: pos.quantity,
                            entry_price: pos.entry_price,
                            stop_loss: Some(pos.stop_loss),
                            take_profit: Some(pos.take_profit),
                            entry_fee: pos.entry_fee,
                            opened_decision_id: decision_id,
                            open_order_id: Some(order_id),
                            opened_at_ns: pos.opened_at_ns,
                            metadata: serde_json::json!({}),
                        },
                    )
                    .await
                    .map_err(|e| format!("insert position failed: {e}"))?;
                }
            }
            platform_algo::OrderAction::Exit => {
                if let Some(closed) = &outcome.closed {
                    let open_row = db::platform_algo::get_open_position(
                        database.pool(),
                        bot_id,
                        &order.symbol,
                    )
                    .await
                    .map_err(|e| format!("get open position failed: {e}"))?;
                    if let Some(open_row) = open_row {
                        db::platform_algo::close_position(
                            database.pool(),
                            open_row.id,
                            order.price,
                            order.fee,
                            closed.realized_pnl,
                            &closed.exit_reason,
                            Some(order_id),
                            closed.closed_at_ns,
                        )
                        .await
                        .map_err(|e| format!("close position failed: {e}"))?;
                    }
                }
            }
        }
    }
    Ok(persisted)
}

/// Run platform-algo top-down slave analysis for one symbol and return master decision.
pub async fn analyze(
    State(state): State<AppState>,
    ApiQuery(q): ApiQuery<AnalyzeQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let symbol = q.symbol.trim().to_uppercase();
    if symbol.is_empty() {
        return Err(ApiError::bad_request(
            "INVALID_SYMBOL",
            "symbol is required",
        ));
    }
    let ladder = parse_ladder(&q.ladder.unwrap_or_else(|| "4h,1h,15m,5m".to_string()))?;
    let lookback = q.lookback.unwrap_or(200).clamp(50, 500);
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let series = load_series(&state, &symbol, &ladder, lookback, now_ns).await?;
    let cfg = PlatformBotConfig::paper_v1(PLATFORM_BOT_NAME, "binance", vec![symbol.clone()]);
    let decision = analyze_symbol(&cfg, &symbol, now_ns, &series, &[]);

    Ok(Json(serde_json::json!({
        "symbol": symbol,
        "as_of_ns": now_ns,
        "ladder": ladder.iter().map(|tf| format!("{tf:?}")).collect::<Vec<_>>(),
        "decision": decision,
    })))
}

#[derive(Debug, Deserialize)]
pub struct RunOnceRequest {
    pub symbols: Vec<String>,
    pub ladder: Option<String>,
    pub lookback: Option<usize>,
    pub venue: Option<String>,
    pub persist: Option<bool>,
    /// Platform paper capital override.
    pub capital: Option<f64>,
}

/// Run one platform-algo cycle over symbols (paper). Optionally persists
/// runs/reports/decisions and paper orders/positions.
pub async fn run_once(
    State(state): State<AppState>,
    Json(req): Json<RunOnceRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let symbols: Vec<String> = req
        .symbols
        .iter()
        .map(|s| s.trim().to_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    if symbols.is_empty() {
        return Err(ApiError::bad_request(
            "INVALID_SYMBOLS",
            "symbols is required",
        ));
    }
    let ladder = parse_ladder(&req.ladder.unwrap_or_else(|| "4h,1h,15m,5m".to_string()))?;
    let lookback = req.lookback.unwrap_or(200).clamp(50, 500);
    let venue = req.venue.unwrap_or_else(|| "binance".to_string());
    let persist = req.persist.unwrap_or(true);
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let exec_cfg = exec_config_from_env();

    let db = state.db.clone();
    let (bot_id, run_id, bot_cfg, bot_key, mut portfolio) = if persist {
        let Some(db) = db.as_ref() else {
            return Err(ApiError::bad_request(
                "DB_UNAVAILABLE",
                "database is not configured; set persist=false for dry run",
            ));
        };
        let mut bot = match db::platform_algo::find_bot_by_name(db.pool(), PLATFORM_BOT_NAME, &venue)
            .await
            .map_err(|e| ApiError::internal(format!("find bot failed: {e}")))?
        {
            Some(existing) => {
                if let Some(capital) = req.capital.filter(|c| c.is_finite() && *c > 0.0) {
                    if (existing.capital - capital).abs() > 1e-9 {
                        db::platform_algo::set_bot_capital(db.pool(), existing.id, capital)
                            .await
                            .map_err(|e| {
                                ApiError::internal(format!("set bot capital failed: {e}"))
                            })?;
                        db::platform_algo::get_bot(db.pool(), existing.id)
                            .await
                            .map_err(|e| ApiError::internal(format!("reload bot failed: {e}")))?
                            .unwrap_or(existing)
                    } else {
                        existing
                    }
                } else if existing.capital <= 0.0 {
                    let capital = env_paper_capital();
                    db::platform_algo::set_bot_capital(db.pool(), existing.id, capital)
                        .await
                        .map_err(|e| ApiError::internal(format!("set bot capital failed: {e}")))?;
                    db::platform_algo::get_bot(db.pool(), existing.id)
                        .await
                        .map_err(|e| ApiError::internal(format!("reload bot failed: {e}")))?
                        .unwrap_or(existing)
                } else {
                    existing
                }
            }
            None => {
                let symbols_json =
                    serde_json::to_value(&symbols).unwrap_or(serde_json::json!([]));
                let ladder_json = serde_json::to_value(
                    ladder.iter().map(|t| format!("{t:?}")).collect::<Vec<_>>(),
                )
                .unwrap_or(serde_json::json!([]));
                let base_cfg =
                    PlatformBotConfig::paper_v1(PLATFORM_BOT_NAME, &venue, symbols.clone());
                let capital = req
                    .capital
                    .filter(|c| c.is_finite() && *c > 0.0)
                    .unwrap_or_else(env_paper_capital);
                db::platform_algo::create_bot(
                    db.pool(),
                    &db::platform_algo::NewPlatformAlgoBot {
                        name: base_cfg.name.clone(),
                        mode: "paper".to_string(),
                        venue: venue.clone(),
                        status: "active".to_string(),
                        symbol_universe: symbols_json,
                        ladder: ladder_json,
                        cadence_sec: base_cfg.cadence_sec as i32,
                        capital,
                        max_daily_loss_pct: base_cfg.risk.max_daily_loss_pct,
                        max_position_pct: base_cfg.risk.max_position_pct,
                        max_open_positions: base_cfg.risk.max_open_positions as i32,
                        symbol_cooldown_sec: base_cfg.risk.symbol_cooldown_sec as i32,
                        kill_switch: false,
                        broker_account_ref: None,
                        slaves: serde_json::to_value(&base_cfg.slaves)
                            .unwrap_or(serde_json::json!([])),
                    },
                )
                .await
                .map_err(|e| ApiError::internal(format!("create bot failed: {e}")))?
            }
        };
        bot.capital = if bot.capital > 0.0 {
            bot.capital
        } else {
            env_paper_capital()
        };
        let cfg = config_from_row(&bot, symbols.clone());
        let run = db::platform_algo::create_run(db.pool(), bot.id, now_ns)
            .await
            .map_err(|e| ApiError::internal(format!("create run failed: {e}")))?;
        let portfolio = load_portfolio(db, bot.id, cfg.capital, &symbols, now_ns).await?;
        (
            Some(bot.id),
            Some(run.id),
            cfg,
            bot.id.to_string(),
            portfolio,
        )
    } else {
        let capital = req
            .capital
            .filter(|c| c.is_finite() && *c > 0.0)
            .unwrap_or_else(env_paper_capital);
        let mut cfg = PlatformBotConfig::paper_v1(PLATFORM_BOT_NAME, &venue, symbols.clone());
        cfg.status = BotStatus::Active;
        cfg.capital = capital;
        (
            None,
            None,
            cfg,
            "dry-run".to_string(),
            Portfolio::new(capital),
        )
    };

    let mut decisions = Vec::new();
    let mut errors = Vec::new();
    for symbol in &symbols {
        match load_series(&state, symbol, &ladder, lookback, now_ns).await {
            Ok(series) => {
                let decision = analyze_symbol(&bot_cfg, symbol, now_ns, &series, &[]);
                let decision_id = if let (Some(db), Some(bot_id), Some(run_id)) =
                    (db.as_ref(), bot_id, run_id)
                {
                    for r in &decision.slave_reports {
                        if let Err(e) = db::platform_algo::insert_slave_report(
                            db.pool(),
                            &db::platform_algo::NewPlatformSlaveReport {
                                run_id,
                                bot_id,
                                symbol: symbol.clone(),
                                slave_id: r.slave_id.clone(),
                                as_of_ns: r.as_of_ns,
                                ladder: serde_json::to_value(&r.ladder)
                                    .unwrap_or(serde_json::json!([])),
                                direction: match r.direction {
                                    platform_algo::SlaveDirection::Bullish => "bullish",
                                    platform_algo::SlaveDirection::Bearish => "bearish",
                                    platform_algo::SlaveDirection::Neutral => "neutral",
                                    platform_algo::SlaveDirection::Unknown => "unknown",
                                }
                                .to_string(),
                                strength: r.strength,
                                confidence: r.confidence,
                                vote_eligible: r.vote_eligible,
                                veto: r.veto,
                                data_quality: r.data_quality.clone(),
                                report: serde_json::to_value(r)
                                    .unwrap_or(serde_json::json!({})),
                            },
                        )
                        .await
                        {
                            errors.push(serde_json::json!({
                                "symbol": symbol,
                                "stage": "slave_report_persist",
                                "slave_id": r.slave_id,
                                "error": format!("{e}")
                            }));
                        }
                    }
                    match db::platform_algo::insert_decision(
                        db.pool(),
                        &db::platform_algo::NewPlatformDecision {
                            run_id,
                            bot_id,
                            symbol: symbol.clone(),
                            as_of_ns: decision.as_of_ns,
                            decision: decision_db_str(decision.decision).to_string(),
                            score: decision.score,
                            confidence: decision.confidence,
                            used_sources: serde_json::to_value(&decision.used_sources)
                                .unwrap_or(serde_json::json!([])),
                            ignored_sources: serde_json::to_value(&decision.ignored_sources)
                                .unwrap_or(serde_json::json!([])),
                            disagreements: serde_json::to_value(&decision.disagreements)
                                .unwrap_or(serde_json::json!([])),
                            explanation: decision.explanation.clone(),
                        },
                    )
                    .await
                    {
                        Ok(id) => Some(id),
                        Err(e) => {
                            errors.push(serde_json::json!({
                                "symbol": symbol,
                                "stage": "decision_persist",
                                "error": format!("{e}")
                            }));
                            None
                        }
                    }
                } else {
                    None
                };

                let finest = series.iter().min_by_key(|(tf, _)| tf.nanos());
                let outcome = match finest.and_then(|(tf, candles)| {
                    candles.last().map(|candle| {
                        (
                            *tf,
                            PriceBar {
                                open: candle.open,
                                high: candle.high,
                                low: candle.low,
                                close: candle.close,
                                bar_close_ns: candle.open_time + tf.nanos(),
                            },
                        )
                    })
                }) {
                    Some((_, bar)) => execute_paper_decision(
                        &mut portfolio,
                        &bot_cfg,
                        &exec_cfg,
                        &bot_key,
                        &decision,
                        &bar,
                        now_ns,
                    ),
                    None => ExecutionOutcome::no_action("no finest candle for execution"),
                };

                if let (Some(db), Some(bot_id), Some(run_id)) =
                    (db.as_ref(), bot_id, run_id)
                {
                    if let Err(e) =
                        persist_execution(db, bot_id, run_id, decision_id, &outcome).await
                    {
                        errors.push(serde_json::json!({
                            "symbol": symbol,
                            "stage": "execution_persist",
                            "error": e
                        }));
                    }
                }

                decisions.push(serde_json::json!({
                    "symbol": symbol,
                    "decision": decision.decision,
                    "score": decision.score,
                    "confidence": decision.confidence,
                    "decision_id": decision_id,
                    "execution": outcome,
                }));
            }
            Err(e) => errors.push(serde_json::json!({
                "symbol": symbol,
                "stage": "load",
                "error": format!("{e:?}")
            })),
        }
    }

    if let (Some(db), Some(run_id)) = (db.as_ref(), run_id) {
        let status = if errors.is_empty() { "ok" } else { "error" };
        let err = if errors.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&errors).unwrap_or_default())
        };
        let _ = db::platform_algo::finish_run(
            db.pool(),
            run_id,
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
            status,
            decisions.len() as i32,
            decisions.len() as i32,
            err.as_deref(),
        )
        .await;
    }

    Ok(Json(serde_json::json!({
        "ok": errors.is_empty(),
        "bot_id": bot_id,
        "run_id": run_id,
        "symbols_scanned": decisions.len(),
        "decisions": decisions,
        "errors": errors,
    })))
}

/// Background scheduler for platform algo bot (paper, watchlist). Disabled unless PLATFORM_ALGO_ENABLED=true.
pub fn spawn(state: AppState) {
    let enabled = std::env::var("PLATFORM_ALGO_ENABLED").ok().as_deref() == Some("true");
    if !enabled {
        tracing::info!("platform algo scheduler disabled (set PLATFORM_ALGO_ENABLED=true)");
        return;
    }
    let symbols: Vec<String> = std::env::var("PLATFORM_ALGO_SYMBOLS")
        .unwrap_or_else(|_| "BTCUSDT,ETHUSDT,SOLUSDT".to_string())
        .split(',')
        .map(|s| s.trim().to_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    let ladder = std::env::var("PLATFORM_ALGO_LADDER").unwrap_or_else(|_| "4h,1h,15m,5m".to_string());
    let cadence = std::env::var("PLATFORM_ALGO_CADENCE_SEC")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(300);
    let venue = std::env::var("PLATFORM_ALGO_VENUE").unwrap_or_else(|_| "binance".to_string());
    tracing::info!(?symbols, %ladder, cadence, %venue, "platform algo scheduler enabled");
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(cadence.max(60)));
        loop {
            tick.tick().await;
            let req = RunOnceRequest {
                symbols: symbols.clone(),
                ladder: Some(ladder.clone()),
                lookback: Some(200),
                venue: Some(venue.clone()),
                persist: Some(true),
                capital: None,
            };
            match run_once(State(state.clone()), Json(req)).await {
                Ok(Json(v)) => tracing::info!(result=%v, "platform algo run complete"),
                Err(e) => tracing::warn!(error=?e, "platform algo run failed"),
            }
        }
    });
}
