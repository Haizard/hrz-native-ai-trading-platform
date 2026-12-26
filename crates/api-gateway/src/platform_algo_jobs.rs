//! Isolated per-symbol research jobs. CPU work is limited to one blocking worker.
use super::{ApiError, AppState, Candle, PlatformAdmin, Timeframe};
use axum::extract::{Path, State};
use axum::Json;
use platform_algo::training::{self, TrainingConfig};
use platform_algo::{BacktestRequest, StrategyCandidate};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::Semaphore;

#[derive(Debug, Deserialize)]
pub struct BacktestBySymbol {
    pub symbols: Vec<String>,
    pub ladder: Option<String>,
    pub lookback_bars: Option<usize>,
    pub candidate: Option<StrategyCandidate>,
    pub neural_architectures: Option<Vec<String>>,
    pub neural_epochs: Option<usize>,
    /// Total entry and exit cost in basis points for the neural holdout simulation.
    pub neural_cost_bps: Option<f64>,
    /// Walk-forward training or historical checkpoint replay inside the portfolio.
    pub neural_replay_mode: Option<String>,
    pub neural_vote_enabled: Option<bool>,
    pub kronos_vote_enabled: Option<bool>,
    pub neural_retrain_every: Option<usize>,
    pub neural_min_history: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct TrainBySymbol {
    pub symbols: Vec<String>,
    pub timeframe: Option<String>,
    pub lookback_bars: Option<usize>,
    pub config: Option<TrainingConfig>,
    /// Optional architectures for the isolated neural worker.
    pub neural_architectures: Option<Vec<String>>,
    /// Neural worker epochs, independently bounded from the baseline trainer.
    pub neural_epochs: Option<usize>,
}

#[derive(Clone, serde::Serialize)]
struct Job {
    id: String,
    kind: &'static str,
    status: &'static str,
    done: usize,
    total: usize,
    current_symbol: Option<String>,
    results: Vec<serde_json::Value>,
    cancel: bool,
    started_at_ns: i64,
    finished_at_ns: Option<i64>,
}
type Handle = Arc<Mutex<Job>>;
static JOBS: LazyLock<Mutex<HashMap<String, Handle>>> = LazyLock::new(Default::default);
static WORKER: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));

fn lock(job: &Handle) -> std::sync::MutexGuard<'_, Job> {
    job.lock().unwrap_or_else(|p| p.into_inner())
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
}
fn symbols(input: Vec<String>) -> Result<Vec<String>, ApiError> {
    let mut seen = HashSet::new();
    let out: Vec<_> = input
        .into_iter()
        .map(|s| {
            let s = s.trim();
            if s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                s.to_ascii_uppercase()
            } else {
                s.to_string()
            }
        })
        .filter(|s| !s.is_empty() && seen.insert(s.to_ascii_uppercase()))
        .collect();
    if out.is_empty()
        || out.len() > 32
        || out.iter().any(|s| {
            s.len() > 40
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" _:-/()".contains(&b))
        })
    {
        return Err(ApiError::bad_request(
            "INVALID_SYMBOLS",
            "provide 1 to 32 valid symbols",
        ));
    }
    Ok(out)
}
fn create(kind: &'static str, total: usize) -> Result<Handle, ApiError> {
    let mut jobs = JOBS.lock().unwrap_or_else(|p| p.into_inner());
    jobs.retain(|_, h| {
        let j = lock(h);
        j.finished_at_ns
            .map_or(true, |t| now().saturating_sub(t) < 1_800_000_000_000)
    });
    if jobs.len() >= 32 {
        return Err(ApiError::bad_request(
            "JOB_LIMIT",
            "too many retained research jobs",
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let job = Arc::new(Mutex::new(Job {
        id: id.clone(),
        kind,
        status: "queued",
        done: 0,
        total,
        current_symbol: None,
        results: Vec::new(),
        cancel: false,
        started_at_ns: now(),
        finished_at_ns: None,
    }));
    jobs.insert(id, job.clone());
    Ok(job)
}
fn response(job: &Handle) -> Json<serde_json::Value> {
    Json(serde_json::to_value(&*lock(job)).unwrap_or_default())
}
fn finish(job: &Handle) {
    let mut j = lock(job);
    j.status = if j.cancel { "cancelled" } else { "completed" };
    j.current_symbol = None;
    j.finished_at_ns = Some(now());
}
async fn load(
    state: &AppState,
    symbol: &str,
    ladder: &[Timeframe],
    bars: usize,
) -> Result<Vec<(Timeframe, Vec<Candle>)>, String> {
    let as_of = now();
    let mut series = Vec::new();
    for tf in ladder {
        let from = as_of.saturating_sub(tf.nanos().saturating_mul(bars as i64 + 2));
        let window = state
            .windows
            .candles(symbol, *tf, from, as_of)
            .await
            .map_err(|e| e.to_string())?;
        let mut candles = window.candles;
        candles.retain(|c| {
            c.open_time.saturating_add(tf.nanos()) <= as_of && c.symbol.eq_ignore_ascii_case(symbol)
        });
        candles.sort_by_key(|c| c.open_time);
        candles.dedup_by_key(|c| c.open_time);
        if candles.len() > bars {
            candles.drain(..candles.len() - bars);
        }
        series.push((*tf, candles));
    }
    Ok(series)
}
fn begin_symbol(job: &Handle, symbol: &str) -> bool {
    let mut j = lock(job);
    if j.cancel {
        return false;
    }
    j.status = "running";
    j.current_symbol = Some(symbol.into());
    true
}
fn record(job: &Handle, result: serde_json::Value) {
    let mut j = lock(job);
    j.results.push(result);
    j.done += 1;
}

fn validate_neural(architectures: &[String], epochs: usize) -> Result<(), ApiError> {
    if !architectures.is_empty() && (!crate::platform_neural::valid_architectures(architectures)
        || !(1..=30).contains(&epochs)) {
        return Err(ApiError::bad_request("INVALID_NEURAL_CONFIG", "invalid neural architectures or epochs"));
    }
    if !architectures.is_empty() && !crate::platform_neural::configured() {
        return Err(ApiError::bad_request("NEURAL_WORKER_UNAVAILABLE", "configure the neural worker first"));
    }
    Ok(())
}

fn validate_backtest_neural(req: &BacktestBySymbol) -> Result<(Vec<String>, usize, f64), ApiError> {
    let architectures = req.neural_architectures.clone().unwrap_or_default();
    let epochs = req.neural_epochs.unwrap_or(5);
    let cost = req.neural_cost_bps.unwrap_or(10.0);
    validate_neural(&architectures, epochs)?;
    if let Some(mode) = req.neural_replay_mode.as_deref() {
        if !matches!(mode, "walk_forward" | "checkpoints") || architectures.is_empty()
            || !(100..=5000).contains(&req.neural_retrain_every.unwrap_or(1000))
            || !(200..=5000).contains(&req.neural_min_history.unwrap_or(1200)) {
            return Err(ApiError::bad_request("INVALID_NEURAL_REPLAY", "invalid replay mode or training bounds"));
        }
    } else if req.neural_vote_enabled.unwrap_or(false) {
        return Err(ApiError::bad_request("INVALID_NEURAL_REPLAY", "neural voting requires a replay mode"));
    }
    if !cost.is_finite() || !(0.0..=1000.0).contains(&cost) {
        return Err(ApiError::bad_request("INVALID_NEURAL_CONFIG", "invalid round-trip cost"));
    }
    Ok((architectures, epochs, cost))
}

async fn load_books(state: &AppState, symbol: &str, as_of: i64) -> Vec<analytics_core::types::OrderBookSnapshot> {
    let source = state.bots.history_source();
    let mut books = if let Some(db) = state.db.as_ref() {
        match db::orderbook_history_from_source(db.pool(), &source, symbol, as_of, 5000).await {
            Ok(history) => history,
            Err(error) => {
                tracing::warn!(%error, %symbol, "unable to load retained order books");
                Vec::new()
            }
        }
    } else { Vec::new() };
    if books.is_empty() && state.bots.feed_history_source().as_ref() == Some(&source) {
        books = state.windows.live().book_history(symbol).into_iter()
            .filter(|b| b.timestamp <= as_of && b.symbol.eq_ignore_ascii_case(symbol)).collect();
    }
    books.sort_by_key(|b| b.timestamp);
    books.dedup_by_key(|b| b.timestamp);
    books
}

async fn prepare_portfolio_replay(
    state: &AppState, req: &BacktestBySymbol, symbol: &str,
    series: &[(Timeframe, Vec<Candle>)], architectures: &[String], epochs: usize,
) -> Result<Option<platform_algo::backtest::PortfolioNeuralReplay>, String> {
    let mode = req.neural_replay_mode.as_deref();
    let kronos = req.kronos_vote_enabled.unwrap_or(false);
    if mode.is_none() && !kronos { return Ok(None); }
    let mut replay = platform_algo::backtest::PortfolioNeuralReplay {
        neural_vote: req.neural_vote_enabled.unwrap_or(false), ..Default::default()
    };
    if kronos {
        replay.kronos_available_from_ns = Some(std::env::var("KRONOS_AVAILABLE_FROM_NS")
            .ok().and_then(|v| v.parse::<i64>().ok()).filter(|v| *v > 0)
            .ok_or("set KRONOS_AVAILABLE_FROM_NS to the verified checkpoint availability timestamp")?);
    }
    if let Some(mode) = mode {
        let as_of = now();
        let source = state.bots.history_source();
        let books = if architectures.iter().any(|a| a == "deeplob") {
            load_books(state, symbol, as_of).await
        } else { Vec::new() };
        let response = crate::platform_neural::portfolio_replay(source.as_str(), symbol, series,
            &books, architectures, mode, epochs, req.neural_retrain_every.unwrap_or(1000),
            req.neural_min_history.unwrap_or(1200), 30, as_of).await?;
        if let Some(warnings) = response.get("warnings").and_then(|v| v.as_array()) {
            replay.warnings.extend(warnings.iter().filter_map(|v| v.as_str().map(str::to_owned)));
        }
        if let Some(points) = response.get("predictions").and_then(|v| v.as_array()) {
            for point in points {
                let t = point.get("as_of_ns").and_then(|v| v.as_i64()).ok_or("invalid replay timestamp")?;
                let models = point.get("models").and_then(|v| v.as_array()).ok_or("invalid replay models")?;
                replay.predictions.insert((symbol.to_owned(), t), serde_json::json!({"models":models}));
            }
        } else { return Err("invalid neural replay response".into()); }
        if replay.predictions.is_empty() {
            replay.warnings.push("No point-in-time neural predictions were available for this symbol".into());
        }
    }
    Ok(Some(replay))
}
/// Start a background backtest for each symbol independently.
pub async fn backtest(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<BacktestBySymbol>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let syms = symbols(req.symbols.clone())?;
    let ladder = super::parse_ladder(req.ladder.as_deref().unwrap_or("4h,1h,15m,5m"))?;
    let bars = req.lookback_bars.unwrap_or(500).clamp(60, 5000);
    let (architectures, epochs, cost_bps) = validate_backtest_neural(&req)?;
    let job = create("backtest", syms.len())?;
    let task = job.clone();
    let reply = response(&job);
    tokio::spawn(async move {
        let _permit = WORKER
            .clone()
            .acquire_owned()
            .await
            .expect("worker semaphore open");
        for symbol in syms {
            if !begin_symbol(&task, &symbol) {
                break;
            }
            let result = match load(&state, &symbol, &ladder, bars).await {
                Err(e) => Err(e),
                Ok(series) => {
                    let replay = match prepare_portfolio_replay(&state, &req, &symbol, &series, &architectures, epochs).await {
                        Ok(r) => r,
                        Err(error) => {
                            record(&task, serde_json::json!({"symbol":symbol,"status":"error","error":error}));
                            continue;
                        }
                    };
                    let neural = if architectures.is_empty() || req.neural_replay_mode.is_some() { serde_json::Value::Null } else {
                        let as_of = now();
                        let source = state.bots.history_source();
                        let books = if architectures.iter().any(|a| a == "deeplob") {
                            load_books(&state, &symbol, as_of).await
                        } else { Vec::new() };
                        let (tf, candles) = series.iter().min_by_key(|(tf, _)| tf.nanos()).expect("validated ladder");
                        match crate::platform_neural::backtest(source.as_str(), &symbol, *tf, candles,
                            &books, &architectures, epochs, 4, cost_bps, as_of).await {
                            Ok(v) => v,
                            Err(error) => serde_json::json!({"error":error}),
                        }
                    };
                    let mut request = BacktestRequest::default();
                    request.symbols = vec![symbol.clone()];
                    request.ladder = ladder.iter().map(ToString::to_string).collect();
                    if let Some(c) = req.candidate.clone() {
                        request.candidate = c;
                    }
                    let data = HashMap::from([(symbol.clone(), series)]);
                    tokio::task::spawn_blocking(move || {
                        platform_algo::backtest::run_backtest_with_neural(&request, &data, replay.as_ref())
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r)
                    .and_then(|report| {
                        let mut value = serde_json::to_value(report).map_err(|e| e.to_string())?;
                        if !neural.is_null() { value["neural_holdout"] = neural; }
                        Ok(value)
                    })
                }
            };
            match result {
                Ok(report) => record(
                    &task,
                    serde_json::json!({"symbol":symbol,"status":"ok","report":report}),
                ),
                Err(e) => record(
                    &task,
                    serde_json::json!({"symbol":symbol,"status":"error","error":e}),
                ),
            }
        }
        finish(&task);
    });
    Ok(reply)
}

/// Run all symbols through a shared paper portfolio and fusion timeline.
pub async fn portfolio_backtest(
    State(state): State<AppState>, _admin: PlatformAdmin,
    Json(req): Json<BacktestBySymbol>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let syms = symbols(req.symbols.clone())?;
    let ladder = super::parse_ladder(req.ladder.as_deref().unwrap_or("4h,1h,15m,5m"))?;
    let bars = req.lookback_bars.unwrap_or(500).clamp(60, 5000);
    let (architectures, epochs, _) = validate_backtest_neural(&req)?;
    if !architectures.is_empty() && req.neural_replay_mode.is_none() {
        return Err(ApiError::bad_request("INVALID_NEURAL_REPLAY", "portfolio neural models require a replay mode"));
    }
    let job = create("portfolio_backtest", syms.len())?;
    let task = job.clone();
    let reply = response(&job);
    tokio::spawn(async move {
        let _permit = WORKER.clone().acquire_owned().await.expect("worker semaphore open");
        let result: Result<serde_json::Value, String> = async {
            let mut data = HashMap::new();
            let mut combined = platform_algo::backtest::PortfolioNeuralReplay::default();
            for symbol in &syms {
                if !begin_symbol(&task, symbol) { return Err("cancelled".into()); }
                let series = load(&state, symbol, &ladder, bars).await?;
                if let Some(replay) = prepare_portfolio_replay(&state, &req, symbol, &series, &architectures, epochs).await? {
                    combined.neural_vote = replay.neural_vote;
                    combined.kronos_available_from_ns = replay.kronos_available_from_ns;
                    combined.predictions.extend(replay.predictions);
                    combined.warnings.extend(replay.warnings);
                }
                data.insert(symbol.clone(), series);
                record(&task, serde_json::json!({"symbol":symbol,"status":"prepared"}));
            }
            let mut request = BacktestRequest::default();
            request.symbols = syms.clone();
            request.ladder = ladder.iter().map(ToString::to_string).collect();
            if let Some(c) = req.candidate.clone() { request.candidate = c; }
            let report = tokio::task::spawn_blocking(move ||
                platform_algo::backtest::run_backtest_with_neural(&request, &data, Some(&combined)))
                .await.map_err(|e| e.to_string())??;
            serde_json::to_value(report).map_err(|e| e.to_string())
        }.await;
        match result {
            Ok(report) => lock(&task).results.push(serde_json::json!({"status":"ok","portfolio":report})),
            Err(error) => lock(&task).results.push(serde_json::json!({"status":"error","error":error})),
        }
        finish(&task);
    });
    Ok(reply)
}
/// Train and persist the available per-symbol logistic and neural baseline.
pub async fn train(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<TrainBySymbol>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let syms = symbols(req.symbols)?;
    let tf = super::parse_timeframe(req.timeframe.as_deref().unwrap_or("15m"))
        .ok_or_else(|| ApiError::bad_request("INVALID_TIMEFRAME", "invalid training timeframe"))?;
    let db = super::require_db(&state)?;
    let bars = req.lookback_bars.unwrap_or(1000).clamp(80, 20000);
    let config = req.config.unwrap_or_default();
    let architectures = req.neural_architectures.unwrap_or_default();
    let neural_epochs = req.neural_epochs.unwrap_or(5);
    validate_neural(&architectures, neural_epochs)?;
    if !config.learning_rate.is_finite()
        || !config.l2.is_finite()
        || !config.train_fraction.is_finite()
        || config.horizon == 0
        || config.horizon > 50
        || config.epochs < 5
        || config.epochs > 1000
    {
        return Err(ApiError::bad_request(
            "INVALID_TRAINING_CONFIG",
            "invalid training parameters",
        ));
    }
    let job = create("train", syms.len())?;
    let task = job.clone();
    let reply = response(&job);
    tokio::spawn(async move {
        let _permit = WORKER
            .clone()
            .acquire_owned()
            .await
            .expect("worker semaphore open");
        for symbol in syms {
            if !begin_symbol(&task, &symbol) {
                break;
            }
            let result: Result<serde_json::Value,String> = async {
                let series = load(&state,&symbol,&[tf],bars).await?;
                let candles = series.into_iter().next().map(|s| s.1).unwrap_or_default();
                let neural = if architectures.is_empty() { serde_json::Value::Null } else {
                    let as_of = now();
                    let source = state.bots.history_source();
                    let books = if architectures.iter().any(|a| a == "deeplob") {
                        load_books(&state, &symbol, as_of).await
                    } else { Vec::new() };
                    match crate::platform_neural::train(source.as_str(), &symbol, tf, &candles, &books, &architectures,
                        neural_epochs, config.horizon, as_of).await {
                        Ok(v) => v,
                        Err(error) => serde_json::json!({"error":error}),
                    }
                };
                let sym = symbol.clone();
                let conf = config.clone();
                let model = tokio::task::spawn_blocking(move || training::train_symbol_model(&sym,&tf.to_string(),&candles,&conf,now()))
                    .await.map_err(|e| e.to_string())??;
                let artifact = serde_json::to_value(&model).map_err(|e| e.to_string())?;
                db::platform_algo_models::save(db.pool(), &model.symbol, &model.timeframe, model.trained_at_ns, &artifact)
                    .await.map_err(|e| e.to_string())?;
                training::store_model(model.clone());
                Ok(serde_json::json!({"symbol":symbol,"status":"ok","timeframe":model.timeframe,
                    "samples":model.samples,"holdout_samples":model.holdout_samples,"holdout_accuracy":model.holdout_accuracy,
                    "trained_at_ns":model.trained_at_ns,"hierarchical_hmm":model.hierarchical_hmm.is_some(),"warnings":model.warnings,"neural":neural}))
            }.await;
            match result {
                Ok(v) => record(&task, v),
                Err(e) => record(
                    &task,
                    serde_json::json!({"symbol":symbol,"status":"error","error":e}),
                ),
            }
        }
        finish(&task);
    });
    Ok(reply)
}
/// Read progress and results for a research job.
pub async fn status(
    State(_state): State<AppState>,
    _admin: PlatformAdmin,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = JOBS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&id)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("research job {id} not found")))?;
    Ok(response(&job))
}
/// Cancel a job between symbols. An in-progress calculation is allowed to finish.
pub async fn cancel(
    State(_state): State<AppState>,
    _admin: PlatformAdmin,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = JOBS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&id)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("research job {id} not found")))?;
    if lock(&job).finished_at_ns.is_none() {
        lock(&job).cancel = true;
    }
    Ok(response(&job))
}
/// List available model metadata without exposing full model weights.
pub async fn models(
    State(_state): State<AppState>,
    _admin: PlatformAdmin,
) -> Json<serde_json::Value> {
    let models: Vec<_> = training::list_models().into_iter().map(|m| serde_json::json!({
        "symbol":m.symbol,"timeframe":m.timeframe,"samples":m.samples,"holdout_accuracy":m.holdout_accuracy,
        "trained_at_ns":m.trained_at_ns,"version":m.version,"warnings":m.warnings
    })).collect();
    let neural_health = crate::platform_neural::health().await;
    Json(serde_json::json!({"models":models,"neural_health":neural_health,"neural_configured":crate::platform_neural::configured(),
        "neural_architectures":crate::platform_neural::ARCHITECTURES}))
}
/// Restore persisted models before scheduled analysis starts.
pub async fn restore(db: &db::Database) {
    match db::platform_algo_models::list(db.pool()).await {
        Ok(models) => {
            for model in models {
                if let Err(error) = training::load_model_json(&model) {
                    tracing::warn!(%error, "invalid platform model artifact");
                }
            }
        }
        Err(error) => tracing::warn!(%error, "could not restore platform models"),
    }
}
