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
}

#[derive(Debug, Deserialize)]
pub struct TrainBySymbol {
    pub symbols: Vec<String>,
    pub timeframe: Option<String>,
    pub lookback_bars: Option<usize>,
    pub config: Option<TrainingConfig>,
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
/// Start a background backtest for each symbol independently.
pub async fn backtest(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<BacktestBySymbol>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let syms = symbols(req.symbols)?;
    let ladder = super::parse_ladder(req.ladder.as_deref().unwrap_or("4h,1h,15m,5m"))?;
    let bars = req.lookback_bars.unwrap_or(500).clamp(60, 5000);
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
                    let mut request = BacktestRequest::default();
                    request.symbols = vec![symbol.clone()];
                    request.ladder = ladder.iter().map(ToString::to_string).collect();
                    if let Some(c) = req.candidate.clone() {
                        request.candidate = c;
                    }
                    let data = HashMap::from([(symbol.clone(), series)]);
                    tokio::task::spawn_blocking(move || {
                        platform_algo::run_backtest(&request, &data)
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r)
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
                    "trained_at_ns":model.trained_at_ns,"hierarchical_hmm":model.hierarchical_hmm.is_some(),"warnings":model.warnings}))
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
    Json(serde_json::json!({"models":models}))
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
