//! `/strategies` and `/backtests` (`docs/12-API-GATEWAY.md`).
//!
//! ## Everything is validated before it is stored
//!
//! A strategy document is data that a bot will later execute. Storing one that
//! does not validate means storing something that will fail at the worst
//! possible moment -- when a bot tries to run it -- rather than now, when the
//! author is looking. So `POST /strategies` validates first and refuses with
//! the validator's own field-level issues.
//!
//! ## Additions to the documented route list
//!
//! `docs/12` says its list is "representative, extend as needed -- document
//! additions here as built". Two are added:
//!
//! * `POST /strategies/validate` -- validate DSL text *without* storing it.
//!   The strategy editor has to underline errors as the user types, before
//!   there is anything to attach an id to. `POST /strategies/{id}/validate` is
//!   also built, because `docs/12` lists it and re-validating a stored document
//!   is the cheap way to answer "is this still runnable after a schema change".
//! * `GET /strategies` and `GET /strategies/{id}/backtests` -- a dashboard
//!   needs to list, and an id alone is not something a user can browse.
//! * `PUT /strategies/{id}` and `DELETE /strategies/{id}`. `docs/13` versions
//!   strategies rather than editing them, so the "update" is a new row: the
//!   old document stays exactly as the backtests under it saw it.
//!
//! ## Ownership is a 404, never a 403
//!
//! A strategy belonging to somebody else reports as *absent*. A 403 would
//! confirm that the id exists, which is a fact a caller has no business
//! learning by guessing.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use std::collections::BTreeMap;

use analytics_core::types::Timeframe;
use backtester::replay::{run_backtest, ReplayConfig, ReplayInput};
use strategy_runtime::{RuntimeConfig, StrategyEngine};

use crate::auth::UserContext;
use crate::billing::{enforce_usage, BillingError, Entitlements, UsageMetric};
use crate::error::ApiError;
use crate::extract::{ApiJson, ApiQuery};
use crate::now_ns;
use crate::plot::Plot;
use crate::AppState;

/// Default page size for list endpoints.
const DEFAULT_LIMIT: i64 = 50;

/// Longest a strategy document may be, in bytes.
///
/// `strategy-dsl` enforces its own size limit; this one exists so a huge body
/// is refused before it is read into memory.
const MAX_SOURCE_BYTES: usize = 256 * 1024;

/// `POST /strategies`.
#[derive(Debug, Deserialize)]
pub struct CreateStrategyRequest {
    /// The DSL document as YAML or JSON text.
    ///
    /// Text rather than a JSON object because that is what all three editor
    /// modes produce: the raw editor has YAML, the visual builder serializes
    /// to JSON, and the agent returns YAML. One field, one path.
    pub source: String,
    /// Who produced it. Defaults to `developer_sdk`.
    pub created_by: Option<String>,
}

/// `POST /strategies/validate`.
#[derive(Debug, Deserialize)]
pub struct ValidateRequest {
    /// The DSL document as YAML or JSON text.
    pub source: String,
}

/// `POST /strategies/{id}/backtest`.
#[derive(Debug, Deserialize)]
pub struct BacktestRequest {
    /// Symbol to replay.
    pub symbol: String,
    /// Window start, `YYYY-MM-DD`, inclusive.
    pub from: String,
    /// Window end, `YYYY-MM-DD`, inclusive.
    pub to: String,
    /// Resolution to resample from when a declared timeframe has no candles.
    #[serde(default = "default_source_timeframe")]
    pub source_timeframe: String,
    /// Slippage applied to market orders, in basis points.
    #[serde(default = "default_slippage_bps")]
    pub slippage_bps: f64,
    /// Percentage commission charged per side, in basis points.
    #[serde(default)]
    pub commission_bps: Option<f64>,
    /// docs/24 S4: an inline pine-lite source replaces the stored document
    /// for THIS backtest. `representation` must be `"pine-lite"`; when the
    /// pair is absent the stored DSL document is replayed as before. The
    /// run still attributes to the strategy in the path -- a what-if
    /// backtest recorded against it.
    #[serde(default)]
    pub representation: Option<String>,
    /// The inline pine-lite source, sent together with `representation`.
    #[serde(default)]
    pub source: Option<String>,
}

fn default_source_timeframe() -> String {
    "1m".to_string()
}

const fn default_slippage_bps() -> f64 {
    2.0
}

/// A strategy as a client sees it.
#[derive(Debug, Serialize)]
pub struct StrategyResponse {
    /// Row id.
    pub id: String,
    /// The document's own name.
    pub name: String,
    /// The document's own version.
    pub version: String,
    /// Who produced it.
    pub created_by: String,
    /// When it was stored, unix nanos.
    pub created_at: i64,
    /// The document itself.
    pub document: serde_json::Value,
    /// The row this version replaced, on a `PUT`.
    ///
    /// Absent everywhere else. Carried so a caller that just saved an edit can
    /// see that it now holds a *new* id -- otherwise the natural reading is
    /// "the document I PUT to was modified", which is the one thing that does
    /// not happen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
}

impl From<db::strategies::StrategyRow> for StrategyResponse {
    fn from(row: db::strategies::StrategyRow) -> Self {
        Self {
            id: row.id.to_string(),
            name: row.name,
            version: row.version,
            created_by: row.created_by,
            created_at: row.created_at,
            document: row.document,
            supersedes: None,
        }
    }
}

/// A backtest as a client sees it.
#[derive(Debug, Serialize)]
pub struct BacktestResponse {
    /// Row id.
    pub id: String,
    /// The strategy it ran.
    pub strategy_id: String,
    /// Symbol tested.
    pub symbol: String,
    /// Window start, unix nanos.
    pub from: i64,
    /// Window end, unix nanos.
    pub to: i64,
    /// When it ran, unix nanos.
    pub created_at: i64,
    /// The performance report.
    pub report: serde_json::Value,
    /// The equity curve, already scaled for drawing.
    ///
    /// `null` when there is nothing to draw, which covers two cases the panel
    /// can tell apart using `report.total_trades`: the run took no trades, or
    /// it was stored before the curve was kept. See [`equity_plot`].
    ///
    /// It is a sibling of `report` rather than a field inside it because the
    /// report is the backtester's document, stored verbatim and handed back
    /// untouched; the scaling is the gateway's presentational addition to it,
    /// and mixing the two would mean the stored report is no longer exactly
    /// what the backtester produced.
    pub equity_plot: Option<Plot>,
}

impl From<db::strategies::BacktestRow> for BacktestResponse {
    fn from(row: db::strategies::BacktestRow) -> Self {
        // Borrowed before the row is moved apart below.
        let equity_plot = equity_plot(&row.report);
        Self {
            id: row.id.to_string(),
            strategy_id: row.strategy_id.to_string(),
            symbol: row.symbol,
            from: row.date_from,
            to: row.date_to,
            created_at: row.created_at,
            report: row.report,
            equity_plot,
        }
    }
}

/// Scale a stored run's equity curve so the panel has nothing left to compute.
///
/// The curve is read out of the report rather than recomputed from the trades,
/// for the same reason the report is stored at all: a backtest is an
/// observation made at a moment (`docs/13`), and the candles underneath it may
/// since have been corrected.
///
/// The run also *started* flat, so the series is drawn from zero rather than
/// from wherever the first trade left it -- otherwise a run whose first trade
/// won looks like it began in profit.
fn equity_plot(report: &serde_json::Value) -> Option<Plot> {
    // Only the curve is read, so a report of any size costs one walk of its
    // JSON and no allocation of its trades. `serde(default)` because this is
    // the same field as `BacktestReport::equity_curve`, and every run stored
    // before it existed is a document without it.
    #[derive(Deserialize)]
    struct Curve {
        #[serde(default)]
        equity_curve: Vec<f64>,
    }

    let curve = Curve::deserialize(report).ok()?.equity_curve;
    if curve.is_empty() {
        return None;
    }

    let mut values = Vec::with_capacity(curve.len() + 1);
    values.push(0.0);
    values.extend_from_slice(&curve);
    crate::plot::series(&values)
}

/// What a validation attempt found.
#[derive(Debug, Serialize)]
pub struct ValidationResponse {
    /// Always true on a 200 -- a failure is a 4xx with the issues.
    pub valid: bool,
    /// The document's name, so a caller can confirm it parsed the right thing.
    pub name: String,
    /// The document's version.
    pub version: String,
    /// The declared timeframes.
    pub timeframes: std::collections::BTreeMap<String, String>,
    /// The parsed document, as the server understood it.
    ///
    /// Present so the visual builder can populate itself from text without
    /// growing a second YAML parser on the client -- and, more to the point, a
    /// second opinion about what the schema means. The builder sends the raw
    /// text here, reads this back, and the two can never disagree because there
    /// is only one parser.
    pub document: serde_json::Value,
}

fn database(state: &AppState) -> Result<&std::sync::Arc<db::Database>, ApiError> {
    state
        .db
        .as_ref()
        .ok_or_else(|| ApiError::unavailable("no database configured; strategies cannot be stored"))
}

/// Parse and validate DSL text.
///
/// The error carries the validator's own `{path, message}` issues, which is what
/// the editor underlines and what the agent's repair loop feeds back to the
/// model (`docs/12`).
fn validate_source(source: &str) -> Result<strategy_dsl::ValidatedStrategy, ApiError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(ApiError::bad_request(
            "STRATEGY_TOO_LARGE",
            format!("a strategy document may be at most {MAX_SOURCE_BYTES} bytes"),
        ));
    }
    let validated = strategy_dsl::parse_and_validate(source).map_err(ApiError::from)?;
    validate_registry_concepts(validated.document())?;
    Ok(validated)
}

/// Verify that a document's registry declarations pin detectors and parameter
/// sets this server can actually evaluate.
pub(crate) fn validate_registry_concepts(
    document: &strategy_dsl::schema::StrategyDocument,
) -> Result<(), ApiError> {
    for declaration in &document.registry_concepts {
        market_data::concepts::concept_version(
            &declaration.concept_id,
            &declaration.concept_version,
        )
        .ok_or_else(|| {
            ApiError::bad_request(
                "CONCEPT_VERSION_UNAVAILABLE",
                format!(
                    "{} version {} is not present in the current or archived concept registry",
                    declaration.concept_id, declaration.concept_version
                ),
            )
        })?;
        let mut parameters = market_data::composer::ParameterMap::new();
        parameters.insert(
            declaration.concept_id.clone(),
            declaration
                .parameters
                .iter()
                .map(|(key, value)| (key.clone(), *value))
                .collect(),
        );
        let versions = std::collections::HashMap::from([(
            declaration.concept_id.clone(),
            declaration.concept_version.clone(),
        )]);
        if let Some(issue) =
            market_data::composer::validate_parameters_for_versions(&parameters, &versions)
                .into_iter()
                .next()
        {
            return Err(ApiError::bad_request(
                "PARAMS_INVALID",
                format!("{}: {}", issue.path, issue.message),
            ));
        }
    }
    Ok(())
}

/// `POST /strategies/{id}/sweep` body.
#[derive(Debug, Deserialize)]
pub struct SweepRequest {
    /// Symbol to replay.
    pub symbol: String,
    /// Window start, `YYYY-MM-DD`, inclusive.
    pub from: String,
    /// Window end, `YYYY-MM-DD`, inclusive.
    pub to: String,
    /// Resolution to resample from when a declared timeframe has no candles.
    #[serde(default = "default_source_timeframe")]
    pub source_timeframe: String,
}

/// `POST /strategies/{id}/sweep` response: one table per `threshold()`.
#[derive(Debug, Serialize)]
pub struct SweepResponse {
    /// One result per swept parameter, in document order.
    pub parameters: Vec<crate::parameter_sweep::SweepResult>,
}

/// `POST /strategies/{id}/sweep` -- sweep every `threshold()` over a small
/// grid and report what each value did.
///
/// The window is loaded **once** and every variant replays over the same
/// candles, so the comparison between grid points is honest: the only thing
/// that changes is the number, not the data underneath it.
///
/// # Errors
/// 404 when the strategy is not the caller's; 422 when the stored source no
/// longer parses (a drifted row, not a swept variant); 400 on a bad window.
pub async fn parameter_sweep(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<SweepRequest>,
) -> Result<Json<SweepResponse>, ApiError> {
    let database = database(&state)?;
    let id = parse_id(&id, "strategy")?;
    let row = db::strategies::get_strategy(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such strategy"))?;

    let source = serde_json::to_string(&row.document)
        .map_err(|e| ApiError::internal(format!("the stored document is not readable: {e}")))?;
    // Re-validated up front so the 404/422 contract is about the *base*
    // document; per-variant failures come back in the table as skips.
    strategy_dsl::parse_and_validate(&source).map_err(ApiError::from)?;

    let source_timeframe: Timeframe = request.source_timeframe.parse().map_err(|e| {
        ApiError::bad_request(
            "TIMEFRAME_INVALID",
            format!(
                "unknown source timeframe `{}`: {e}",
                request.source_timeframe
            ),
        )
    })?;
    let from_ns = parse_date_ns(&request.from)?;
    let to_ns = parse_date_ns(&request.to)? + 86_400 * 1_000_000_000;
    if to_ns <= from_ns {
        return Err(ApiError::bad_request(
            "WINDOW_INVALID",
            "`to` must not be before `from`",
        ));
    }
    let entitlements = enforce_usage(&state, user.user_id, UsageMetric::Backtest, 1).await?;
    let (from_ns, _) = clamp_history(&entitlements, from_ns, to_ns, source_timeframe)?;
    let symbol = request.symbol.to_uppercase();

    let document: strategy_dsl::StrategyDocument = serde_json::from_value(row.document.clone())
        .map_err(|e| ApiError::internal(format!("the stored document is not readable: {e}")))?;
    let series = db::loading::load_timeframe_series(
        database.pool(),
        &symbol,
        &document.timeframes,
        from_ns,
        to_ns,
        source_timeframe,
    )
    .await?;

    let input = crate::parameter_sweep::SweepInput {
        source,
        symbol,
        from_ns,
        to_ns: to_ns - 1,
        series,
    };
    let parameters = crate::parameter_sweep::sweep(&input)
        .map_err(|e| ApiError::coded(StatusCode::UNPROCESSABLE_ENTITY, "SWEEP_REFUSED", e))?;
    Ok(Json(SweepResponse { parameters }))
}

/// `POST /strategies/{id}/search` body.
#[derive(Debug, Deserialize)]
pub struct GoalSearchRequest {
    /// Symbol to replay.
    pub symbol: String,
    /// Inclusive window start, `YYYY-MM-DD`.
    pub from: String,
    /// Inclusive window end, `YYYY-MM-DD`.
    pub to: String,
    /// Resolution used to resample missing declared timeframes.
    #[serde(default = "default_source_timeframe")]
    pub source_timeframe: String,
    /// Percentage reserved for in-sample ranking, from 50 through 90.
    #[serde(default = "default_in_sample_pct")]
    pub in_sample_pct: u8,
    /// Slippage on each market-order fill, in basis points.
    #[serde(default = "default_slippage_bps")]
    pub slippage_bps: f64,
    /// Percentage commission charged per side, in basis points.
    #[serde(default)]
    pub commission_bps: f64,
    /// Required user-selected objectives.
    pub goals: crate::parameter_sweep::SearchGoals,
}

const fn default_in_sample_pct() -> u8 {
    70
}

/// `POST /strategies/{id}/search` -- search threshold combinations using only
/// in-sample objectives and report the later holdout independently.
pub async fn goal_search(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<GoalSearchRequest>,
) -> Result<Json<crate::parameter_sweep::GoalSearchResult>, ApiError> {
    let database = database(&state)?;
    let id = parse_id(&id, "strategy")?;
    let row = db::strategies::get_strategy(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such strategy"))?;
    let source = serde_json::to_string(&row.document).map_err(|error| {
        ApiError::internal(format!("the stored document is not readable: {error}"))
    })?;
    strategy_dsl::parse_and_validate(&source).map_err(ApiError::from)?;

    let source_timeframe: Timeframe = request.source_timeframe.parse().map_err(|error| {
        ApiError::bad_request(
            "TIMEFRAME_INVALID",
            format!(
                "unknown source timeframe `{}`: {error}",
                request.source_timeframe
            ),
        )
    })?;
    let from_ns = parse_date_ns(&request.from)?;
    let to_ns = parse_date_ns(&request.to)? + 86_400 * 1_000_000_000;
    if to_ns <= from_ns {
        return Err(ApiError::bad_request(
            "WINDOW_INVALID",
            "`to` must not be before `from`",
        ));
    }
    if !(50..=90).contains(&request.in_sample_pct) {
        return Err(ApiError::bad_request(
            "SEARCH_SPLIT_INVALID",
            "`in_sample_pct` must be between 50 and 90",
        ));
    }
    if !request.commission_bps.is_finite() || !(0.0..=10_000.0).contains(&request.commission_bps) {
        return Err(ApiError::bad_request(
            "COMMISSION_INVALID",
            "`commission_bps` must be between 0 and 10000",
        ));
    }
    if !request.slippage_bps.is_finite() || !(0.0..=10_000.0).contains(&request.slippage_bps) {
        return Err(ApiError::bad_request(
            "SLIPPAGE_INVALID",
            "`slippage_bps` must be between 0 and 10000",
        ));
    }

    let entitlements = enforce_usage(&state, user.user_id, UsageMetric::Backtest, 1).await?;
    let (from_ns, _) = clamp_history(&entitlements, from_ns, to_ns, source_timeframe)?;
    let symbol = request.symbol.to_uppercase();
    let document: strategy_dsl::StrategyDocument = serde_json::from_value(row.document.clone())
        .map_err(|error| {
            ApiError::internal(format!("the stored document is not readable: {error}"))
        })?;
    let series = db::loading::load_timeframe_series(
        database.pool(),
        &symbol,
        &document.timeframes,
        from_ns,
        to_ns,
        source_timeframe,
    )
    .await?;

    let search_input = crate::parameter_sweep::GoalSearchInput {
        source,
        symbol,
        from_ns,
        to_ns: to_ns - 1,
        in_sample_pct: request.in_sample_pct,
        slippage_bps: request.slippage_bps,
        commission_bps: request.commission_bps,
        goals: request.goals,
        series,
    };
    let result =
        tokio::task::spawn_blocking(move || crate::parameter_sweep::goal_search(&search_input))
            .await
            .map_err(|error| ApiError::internal(format!("goal search worker failed: {error}")))?
            .map_err(|error| {
                ApiError::coded(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "GOAL_SEARCH_REFUSED",
                    error,
                )
            })?;
    Ok(Json(result))
}

fn validation_summary(
    validated: &strategy_dsl::ValidatedStrategy,
) -> Result<ValidationResponse, ApiError> {
    let document = validated.document();
    let as_json = serde_json::to_value(document)
        .map_err(|e| ApiError::internal(format!("could not serialize the document: {e}")))?;
    Ok(ValidationResponse {
        valid: true,
        name: document.name.clone(),
        version: document.version.clone(),
        timeframes: document
            .timeframes
            .iter()
            .map(|(name, tf)| (name.clone(), tf.to_string()))
            .collect(),
        document: as_json,
    })
}

/// `POST /strategies`
///
/// # Errors
/// 422 with field-level issues when the document does not validate, 400 when it
/// does not parse, 503 without a database.
pub async fn create(
    State(state): State<AppState>,
    user: UserContext,
    ApiJson(request): ApiJson<CreateStrategyRequest>,
) -> Result<(StatusCode, Json<StrategyResponse>), ApiError> {
    let database = database(&state)?;

    // Two strategy forms, one table (the shape decides): a Concept-Registry
    // composition carries `conditions` and validates against the registry;
    // everything else is the DSL document.
    if request.source.contains("\"conditions\"") {
        let composition: market_data::composer::Composition = serde_json::from_str(&request.source)
            .map_err(|e| {
                ApiError::bad_request(
                    "COMPOSITION_PARSE_FAILED",
                    format!("the composition could not be parsed: {e}"),
                )
            })?;
        if let Err(errors) = market_data::composer::validate(&composition) {
            return Err(ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "COMPOSITION_INVALID",
                errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
        let created_by = request.created_by.unwrap_or_else(|| "developer_sdk".into());
        let stored = serde_json::to_value(&composition)
            .map_err(|e| ApiError::internal(format!("could not serialize the composition: {e}")))?;
        let id = db::strategies::create_strategy(
            database.pool(),
            user.user_id,
            &composition.name,
            &composition.version,
            &stored,
            &created_by,
        )
        .await?;
        return Ok((
            StatusCode::CREATED,
            Json(StrategyResponse {
                id: id.to_string(),
                name: composition.name,
                version: composition.version,
                created_by,
                created_at: crate::now_ns(),
                document: stored,
                supersedes: None,
            }),
        ));
    }

    let validated = validate_source(&request.source)?;
    let document = validated.document();

    let created_by = request.created_by.unwrap_or_else(|| "developer_sdk".into());
    if !matches!(
        created_by.as_str(),
        "ai_agent" | "visual_builder" | "developer_sdk"
    ) {
        return Err(ApiError::bad_request(
            "CREATED_BY_INVALID",
            "`created_by` must be one of `ai_agent`, `visual_builder`, `developer_sdk`",
        ));
    }

    let stored = serde_json::to_value(document)
        .map_err(|e| ApiError::internal(format!("could not serialize the document: {e}")))?;

    let id = db::strategies::create_strategy(
        database.pool(),
        user.user_id,
        &document.name,
        &document.version,
        &stored,
        &created_by,
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(StrategyResponse {
            id: id.to_string(),
            name: document.name.clone(),
            version: document.version.clone(),
            created_by,
            created_at: now_ns(),
            document: stored,
            supersedes: None,
        }),
    ))
}

/// Where the shipped strategy documents live.
///
/// Public because the agent's backtest runner (`research.rs`) resolves skills
/// against the same directory: one constant, or the routes and the runner
/// would disagree about where reference strategies live.
pub const STRATEGY_DIR: &str = "strategies";

/// The document the editor starts with.
///
/// The **calibrated** one, not the spec's example. Both validate, but the spec's
/// example uses `delta > threshold(1500)` and `absorption.detected`, which are
/// written for a deep book and need tick data -- on this deployment it backtests
/// to zero trades. A starting document whose backtest finds nothing makes the
/// whole flow look broken, so the editor opens on the one that produces trades.
const DEFAULT_EXAMPLE: &str = "liquidity-sweep-btcusdt-5m.yaml";

/// One shipped strategy document.
#[derive(Debug, Serialize)]
pub struct ExampleResponse {
    /// The file name, to pass back to `?file=`.
    pub file: String,
    /// The document's own `name`, or the file name when it cannot be read.
    pub name: String,
}

/// `GET /strategies/examples`
///
/// Lists what is shipped, so the editor can offer a choice instead of one
/// hardcoded document.
///
/// # Errors
/// 503 when the directory is not present in this deployment.
pub async fn examples() -> Result<Json<Vec<ExampleResponse>>, ApiError> {
    let entries = std::fs::read_dir(STRATEGY_DIR).map_err(|e| {
        tracing::warn!(
            dir = STRATEGY_DIR,
            error = %e,
            "the strategy examples are not served. A deployed image must contain strategies/ \
             -- the Dockerfile has to copy it."
        );
        ApiError::unavailable("this deployment does not ship the example strategies")
    })?;

    let mut out: Vec<ExampleResponse> = Vec::new();
    for entry in entries.flatten() {
        let file = entry.file_name().to_string_lossy().to_string();
        if !safe_example_name(&file) {
            continue;
        }
        let name = std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("name:").map(str::to_string))
            })
            .map(|name| name.trim().trim_matches('"').to_string())
            .unwrap_or_else(|| file.clone());
        out.push(ExampleResponse { file, name });
    }
    // The default first, so a picker's first entry is what the editor loaded.
    out.sort_by(|a, b| {
        (a.file != DEFAULT_EXAMPLE)
            .cmp(&(b.file != DEFAULT_EXAMPLE))
            .then_with(|| a.file.cmp(&b.file))
    });
    Ok(Json(out))
}

/// Whether a name is a plain YAML file in the strategy directory.
///
/// A path traversal check, and the only reason this route can take a name at
/// all. `..`, a separator or an absolute path would let a request read any file
/// the process can -- so the rule is a positive one: a bare file name, no
/// separators, ending in `.yaml`.
fn safe_example_name(name: &str) -> bool {
    !name.is_empty()
        && name.ends_with(".yaml")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && name != "."
}

/// `GET /strategies/reference`
///
/// Serves one shipped document. Not duplicated into the shell, because
/// `strategy-dsl`'s own test suite pulls these files in with `include_str!` and
/// asserts they validate -- one copy means the editor's starting document and
/// the document the validator is tested against cannot drift apart.
///
/// # Errors
/// 400 for a name that is not a plain YAML file, 404 when it is not shipped.
pub async fn reference(
    ApiQuery(query): ApiQuery<ReferenceQuery>,
) -> Result<axum::response::Response, ApiError> {
    let file = query.file.unwrap_or_else(|| DEFAULT_EXAMPLE.to_string());
    if !safe_example_name(&file) {
        return Err(ApiError::bad_request(
            "EXAMPLE_INVALID",
            "`file` must be a bare `.yaml` file name from GET /strategies/examples",
        ));
    }

    let path = std::path::Path::new(STRATEGY_DIR).join(&file);
    let text = std::fs::read_to_string(&path).map_err(|e| {
        tracing::warn!(path = %path.display(), error = %e, "strategy example not served (404)");
        ApiError::not_found(format!("no example strategy named `{file}`"))
    })?;

    Ok((
        [(axum::http::header::CONTENT_TYPE, "text/yaml; charset=utf-8")],
        text,
    )
        .into_response())
}

/// Query for `GET /strategies/reference`.
#[derive(Debug, Deserialize)]
pub struct ReferenceQuery {
    /// Which example. Defaults to [`DEFAULT_EXAMPLE`].
    pub file: Option<String>,
}

/// `POST /strategies/validate`
///
/// Validates text without storing it, so the editor can check as the user
/// types.
///
/// # Errors
/// 422 with the validator's issues, 400 for a parse failure.
pub async fn validate(
    ApiJson(request): ApiJson<ValidateRequest>,
) -> Result<Json<ValidationResponse>, ApiError> {
    let validated = validate_source(&request.source)?;
    Ok(Json(validation_summary(&validated)?))
}

/// `GET /strategies`
///
/// # Errors
/// 503 without a database.
pub async fn list(
    State(state): State<AppState>,
    user: UserContext,
) -> Result<Json<Vec<StrategyResponse>>, ApiError> {
    let database = database(&state)?;
    let rows =
        db::strategies::list_strategies(database.pool(), user.user_id, DEFAULT_LIMIT).await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// `GET /strategies/{id}`
///
/// # Errors
/// 404 when the strategy does not exist or belongs to someone else.
pub async fn get(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
) -> Result<Json<StrategyResponse>, ApiError> {
    let database = database(&state)?;
    let id = parse_id(&id, "strategy")?;
    let row = db::strategies::get_strategy(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such strategy"))?;
    Ok(Json(row.into()))
}

/// `PUT /strategies/{id}` -- store the next version of a strategy.
///
/// `docs/13` versions strategies instead of editing them, because a backtest
/// has to keep pointing at the exact document that produced its numbers. So
/// this is an insert that returns a **new** id, with `supersedes` naming the
/// row it came from. The old row is left alone, backtests included.
///
/// `created_by` defaults to the previous version's author: an edit does not
/// change who wrote the thing.
///
/// # Errors
/// 404 when the strategy is not the caller's; 422 when the new document does
/// not validate; 503 without a database.
pub async fn update(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<CreateStrategyRequest>,
) -> Result<(StatusCode, Json<StrategyResponse>), ApiError> {
    let database = database(&state)?;
    let id = parse_id(&id, "strategy")?;
    let previous = db::strategies::get_strategy(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such strategy"))?;

    let validated = validate_source(&request.source)?;
    let document = validated.document();
    let created_by = request.created_by.unwrap_or(previous.created_by);
    if !matches!(
        created_by.as_str(),
        "ai_agent" | "visual_builder" | "developer_sdk"
    ) {
        return Err(ApiError::bad_request(
            "CREATED_BY_INVALID",
            "`created_by` must be one of `ai_agent`, `visual_builder`, `developer_sdk`",
        ));
    }

    let stored = serde_json::to_value(document)
        .map_err(|e| ApiError::internal(format!("could not serialize the document: {e}")))?;
    let new_id = db::strategies::create_strategy(
        database.pool(),
        user.user_id,
        &document.name,
        &document.version,
        &stored,
        &created_by,
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(StrategyResponse {
            id: new_id.to_string(),
            name: document.name.clone(),
            version: document.version.clone(),
            created_by,
            created_at: now_ns(),
            document: stored,
            supersedes: Some(previous.id.to_string()),
        }),
    ))
}

/// `DELETE /strategies/{id}`
///
/// Takes the strategy's backtests with it: a report whose document is gone is
/// a set of numbers with nothing behind them.
///
/// Refused while a bot still runs it. `bots.strategy_id` references this row,
/// so the delete would fail at the database -- and a 409 naming the bot count
/// is a different thing from a 500 naming a constraint.
///
/// # Errors
/// 404 when the strategy is not the caller's; 409 while bots reference it; 503
/// without a database.
pub async fn remove(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let database = database(&state)?;
    let id = parse_id(&id, "strategy")?;
    // The read is the ownership check: a strategy that is not the caller's
    // reports as absent, never as forbidden.
    if db::strategies::get_strategy(database.pool(), user.user_id, id)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found("no such strategy"));
    }

    let bots = db::strategies::count_bots_for_strategy(database.pool(), id).await?;
    if bots > 0 {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "STRATEGY_IN_USE",
            format!(
                "{bots} bot(s) run this strategy. Delete them first -- deleting a strategy out \
                 from under a running bot would leave it executing a document that no longer \
                 exists."
            ),
        ));
    }

    db::strategies::delete_strategy(database.pool(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /strategies/{id}/validate`
///
/// Re-validates a stored document. Cheap, and the honest answer to "is this
/// still runnable" after the DSL gains a rule.
///
/// # Errors
/// 404 when the strategy is not the caller's; 422 if the stored document no
/// longer validates.
pub async fn validate_stored(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
) -> Result<Json<ValidationResponse>, ApiError> {
    let database = database(&state)?;
    let id = parse_id(&id, "strategy")?;
    let row = db::strategies::get_strategy(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such strategy"))?;

    let source = serde_json::to_string(&row.document)
        .map_err(|e| ApiError::internal(format!("the stored document is not readable: {e}")))?;
    let validated = validate_source(&source)?;
    Ok(Json(validation_summary(&validated)?))
}

/// `POST /strategies/{id}/backtest`
///
/// Runs the replay and stores the report. The report is stored rather than
/// recomputed on read because the candles underneath it change: a backtest is
/// an observation made at a moment, and `docs/13` keeps it as one.
///
/// # Errors
/// 404 when the strategy is not the caller's; 422 when the window has no data
/// or the document no longer runs.
/// Clamp a requested backtest window to the plan's history depth.
///
/// Depth is an entitlement, not a hard error: a Free window that reaches past
/// the plan starts at the entitled edge instead. Only a window the clamp
/// leaves too short to say anything meaningful is refused, and that refusal
/// is a 402 naming the depth so the client can offer the upgrade.
fn clamp_history(
    entitlements: &Option<Entitlements>,
    from_ns: i64,
    to_ns: i64,
    timeframe: Timeframe,
) -> Result<(i64, bool), ApiError> {
    let Some(entitlements) = entitlements else {
        return Ok((from_ns, false));
    };
    let days = entitlements.limits.history_days;
    if days < 0 {
        return Ok((from_ns, false));
    }
    let earliest = to_ns - days * 86_400 * 1_000_000_000;
    if from_ns >= earliest {
        return Ok((from_ns, false));
    }
    if (to_ns - earliest) / timeframe.nanos() < 30 {
        return Err(BillingError::LimitReached {
            resource: "history_days".to_string(),
            limit: days,
            plan: entitlements.plan,
        }
        .into());
    }
    Ok((earliest, true))
}

pub async fn backtest(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<BacktestRequest>,
) -> Result<(StatusCode, Json<BacktestResponse>), ApiError> {
    let database = database(&state)?;
    let id = parse_id(&id, "strategy")?;
    if request
        .commission_bps
        .is_some_and(|value| !value.is_finite() || !(0.0..=10_000.0).contains(&value))
    {
        return Err(ApiError::bad_request(
            "COMMISSION_INVALID",
            "`commission_bps` must be between 0 and 10000",
        ));
    }
    if !request.slippage_bps.is_finite() || !(0.0..=10_000.0).contains(&request.slippage_bps) {
        return Err(ApiError::bad_request(
            "SLIPPAGE_INVALID",
            "`slippage_bps` must be between 0 and 10000",
        ));
    }

    // Counted from here, so the number is "backtests this platform accepted"
    // rather than "backtests a browser asked for". A 404 on somebody else's
    // strategy is not a backtest, and counting it would make the queue look
    // busy during a probing attack.
    let started = std::time::Instant::now();
    state.metrics.count(
        observability::metrics::BACKTEST_QUEUED,
        "Backtests accepted",
        &observability::metrics::Labels::none(),
    );

    let row = db::strategies::get_strategy(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such strategy"))?;

    // The composition branch: a Concept-Registry document (it carries
    // `conditions`) runs the composer's own backtest core -- the same
    // engine /compositions/backtest serves -- and stores the report under
    // the strategy it ran.
    if row.document.get("conditions").is_some() {
        let composition: market_data::composer::Composition =
            serde_json::from_value(row.document.clone()).map_err(|e| {
                ApiError::bad_request(
                    "COMPOSITION_PARSE_FAILED",
                    format!("the stored document is not a composition: {e}"),
                )
            })?;
        let tf: analytics_core::types::Timeframe = composition.timeframe.parse().map_err(|_| {
            ApiError::bad_request(
                "TIMEFRAME_INVALID",
                format!(
                    "`{}` is not a timeframe this platform serves",
                    composition.timeframe
                ),
            )
        })?;
        let symbol = request.symbol.to_uppercase();
        let from_ns = parse_date_ns(&request.from)?;
        let to_ns = parse_date_ns(&request.to)? + 86_400 * 1_000_000_000;
        if to_ns <= from_ns {
            return Err(ApiError::bad_request(
                "WINDOW_INVALID",
                "`to` must not be before `from`",
            ));
        }
        let entitlements = enforce_usage(&state, user.user_id, UsageMetric::Backtest, 1).await?;
        let (from_ns, _) = clamp_history(&entitlements, from_ns, to_ns, tf)?;
        let limit = (((to_ns - from_ns) / tf.nanos()) as usize).clamp(50, 1000);
        let window = state
            .windows
            .candles_capped(&symbol, tf, from_ns, to_ns, limit)
            .await
            .map_err(|e| {
                ApiError::bad_request("WINDOW_THIN", format!("no candles for {symbol}: {e}"))
            })?;
        let candles = window.candles;
        let plan = market_data::composer::DetectionPlan::for_catalog(&composition.parameters);
        let mut extra_series = Vec::new();
        for name in market_data::composer::involved_timeframes(&composition) {
            if let Ok(extra) = name.parse::<analytics_core::types::Timeframe>() {
                if extra != tf && extra.nanos() > tf.nanos() {
                    extra_series.push((extra, analytics_core::resample::resample(&candles, extra)));
                }
            }
        }
        let mut extra_symbols: Vec<(String, Vec<analytics_core::types::Candle>)> = Vec::new();
        if let Some(sym2) = &composition.symbol2 {
            let sym2 = sym2.to_uppercase();
            let window2 = state
                .windows
                .candles_capped(&sym2, tf, from_ns, to_ns, limit)
                .await
                .map_err(|e| {
                    ApiError::bad_request("SYMBOL2_THIN", format!("no candles for {sym2}: {e}"))
                })?;
            extra_symbols.push((sym2, window2.candles));
        }
        let evaluation = market_data::composer::evaluate_mtf(
            &composition,
            &plan,
            &symbol,
            tf,
            &candles,
            &extra_series,
            &extra_symbols,
        );
        let signals = evaluation.signals;
        let atrs = analytics_core::indicators::atr(&candles, 14);
        let mut intents: Vec<(usize, pine_lite::interp::Intent)> = Vec::new();
        for signal in &signals {
            let stop = match &composition.risk.stop {
                market_data::composer::StopKind::Structure => signal.stop_level,
                market_data::composer::StopKind::AtrMultiple { multiple } => {
                    let entry_bar = (signal.bar + 1).min(candles.len() - 1);
                    atrs[entry_bar].map(|atr| {
                        let entry = candles[entry_bar].open;
                        if signal.long {
                            entry - multiple * atr
                        } else {
                            entry + multiple * atr
                        }
                    })
                }
            };
            intents.push((
                signal.bar,
                pine_lite::interp::Intent::Entry {
                    id: "C".to_string(),
                    long: signal.long,
                    qty: None,
                },
            ));
            if let Some(stop) = stop {
                intents.push((
                    signal.bar,
                    pine_lite::interp::Intent::Exit {
                        id: "C".to_string(),
                        stop: Some(stop),
                        limit: None,
                        trail_points: None,
                        trail_offset: None,
                        trail_price: None,
                        qty_percent: None,
                    },
                ));
            }
            if !composition.risk.partials.is_empty() {
                if let Some(stop) = stop {
                    let entry_bar = (signal.bar + 1).min(candles.len() - 1);
                    let entry = candles[entry_bar].open;
                    let distance = (entry - stop).abs();
                    if distance > 0.0 {
                        for partial in &composition.risk.partials {
                            let target = if signal.long {
                                entry + distance * partial.at_r
                            } else {
                                entry - distance * partial.at_r
                            };
                            intents.push((
                                signal.bar,
                                pine_lite::interp::Intent::Exit {
                                    id: "C".to_string(),
                                    stop: None,
                                    limit: Some(target),
                                    trail_points: None,
                                    trail_offset: None,
                                    trail_price: None,
                                    qty_percent: Some(partial.close_pct),
                                },
                            ));
                        }
                    }
                }
            }
        }
        intents.sort_by_key(|(bar, _)| *bar);
        let percent = match &composition.risk.sizing {
            market_data::composer::SizeKind::FixedFractional { percent } => *percent,
            market_data::composer::SizeKind::Fixed { .. } => 10.0,
            market_data::composer::SizeKind::VolatilityAdjusted { risk_fraction } => {
                risk_fraction * 100.0
            }
            market_data::composer::SizeKind::Kelly { cap } => cap * 100.0,
        };
        let knobs = pine_lite::sim::StrategyHeader {
            default_qty_type: pine_lite::sim::QtyType::PercentOfEquity,
            default_qty_value: percent,
            commission_type: pine_lite::sim::CommissionType::Percent,
            commission_value: request.commission_bps.unwrap_or(4.0) / 100.0,
            slippage_pct: request.slippage_bps / 100.0,
            guards: composition.risk.guards,
            management: composition.risk.management,
            ..pine_lite::sim::StrategyHeader::default()
        };
        let simulation = pine_lite::sim::simulate(&intents, &candles, &knobs);
        let report = serde_json::json!({
            "net_profit": simulation.report.net_profit,
            "total_trades": simulation.report.total_trades,
            "win_rate": simulation.report.win_rate,
            "profit_factor": simulation.report.profit_factor,
            "max_drawdown": simulation.report.max_drawdown,
            "assumptions": {
                "commission_bps": request.commission_bps.unwrap_or(4.0),
                "slippage_bps": request.slippage_bps,
                "return_units": "account currency; non-compounding",
                "ambiguous_bar": "bar-level stop/target ordering follows the Pine-lite simulator",
            },
            "signals": signals.len(),
            "diagnostics": evaluation.diagnostics.iter().map(|(key, at, level, zone)| serde_json::json!({
                "key": match (&key.0, &key.1) {
                    (Some(sym), Some(tf)) => format!("{sym}:{tf}:{}", key.2),
                    (None, Some(tf)) => format!("{tf}:{}", key.2),
                    (Some(sym), None) => format!("{sym}:{}", key.2),
                    (None, None) => key.2.clone(),
                },
                "satisfied": at.is_some(),
                "last_bar": at,
                "level": level,
                "zone": zone,
            })).collect::<Vec<_>>(),
        });
        db::strategies::create_backtest(database.pool(), id, &symbol, from_ns, to_ns, &report)
            .await?;
        return Ok((
            StatusCode::OK,
            Json(BacktestResponse {
                id: id.to_string(),
                strategy_id: id.to_string(),
                symbol: symbol.clone(),
                from: from_ns,
                to: to_ns,
                created_at: crate::now_ns(),
                report,
                equity_plot: None,
            }),
        ));
    }

    // docs/24 S4: the inline pair must be complete and the representation
    // known. Vetting itself happens in the branch below -- a script that
    // does not vet (pyramiding>0, `strategy.risk.*`, unknown syntax) is the
    // same 422 a DSL document that no longer runs gets.
    let inline_source = match (&request.representation, &request.source) {
        (None, None) => None,
        (Some(rep), Some(src)) if rep == "pine-lite" => Some(src.clone()),
        (Some(rep), Some(_)) => {
            return Err(ApiError::bad_request(
                "REPRESENTATION_UNSUPPORTED",
                format!(
                    "unknown representation `{rep}`: this endpoint takes `pine-lite` inline sources; stored strategies replay their own DSL document"
                ),
            ));
        }
        _ => {
            return Err(ApiError::bad_request(
                "REQUEST_INCOMPLETE",
                "`representation` and `source` must be sent together",
            ));
        }
    };

    let inline_vetted = if let Some(source) = inline_source.as_deref() {
        Some(pine_lite::vet(source).map_err(|error| {
            ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "STRATEGY_NOT_RUNNABLE",
                format!("{error:?}"),
            )
        })?)
    } else {
        None
    };
    let declared_commission_bps = inline_vetted
        .as_ref()
        .and_then(|(header, _)| header.strategy.as_ref())
        .filter(|_| request.commission_bps.is_none())
        .map_or(0.0, |strategy| match strategy.commission_type {
            pine_lite::sim::CommissionType::Percent => strategy.commission_value * 100.0,
            pine_lite::sim::CommissionType::Absolute => 0.0,
        });
    let commission_bps = request.commission_bps.unwrap_or(declared_commission_bps);
    if !commission_bps.is_finite() || !(0.0..=10_000.0).contains(&commission_bps) {
        return Err(ApiError::bad_request(
            "COMMISSION_INVALID",
            "effective commission must be between 0 and 10000 basis points per side",
        ));
    }

    let source_timeframe: Timeframe = request.source_timeframe.parse().map_err(|e| {
        ApiError::bad_request(
            "TIMEFRAME_INVALID",
            format!(
                "unknown source timeframe `{}`: {e}",
                request.source_timeframe
            ),
        )
    })?;
    let from_ns = parse_date_ns(&request.from)?;
    let to_ns = parse_date_ns(&request.to)? + 86_400 * 1_000_000_000;
    if to_ns <= from_ns {
        return Err(ApiError::bad_request(
            "WINDOW_INVALID",
            "`to` must not be before `from`",
        ));
    }
    // Depth is measured on the timeframe the strategy actually enters on; a
    // source timeframe only supplies the bars it is resampled from.
    let entry_timeframe = row
        .document
        .get("timeframes")
        .and_then(|timeframes| timeframes.get("entry"))
        .and_then(|name| name.as_str())
        .and_then(|name| name.parse::<Timeframe>().ok())
        .unwrap_or(source_timeframe);
    let entitlements = enforce_usage(&state, user.user_id, UsageMetric::Backtest, 1).await?;
    let (from_ns, _) = clamp_history(&entitlements, from_ns, to_ns, entry_timeframe)?;

    let symbol = request.symbol.to_uppercase();
    let replay_config = ReplayConfig {
        symbol: symbol.clone(),
        from: from_ns,
        to: to_ns - 1,
        simulator: backtester::SimulatorConfig {
            slippage_bps: request.slippage_bps,
            commission_bps,
            ..backtester::SimulatorConfig::default()
        },
        ..ReplayConfig::default()
    };

    // Both paths answer with one report JSON the stored row and the
    // response share. Pine-Lite uses its native simulator so pyramiding,
    // partial exits and trailing orders are not collapsed into replay's
    // single-position signal adapter.
    let (report_json, equity) = if let Some((header, script)) = inline_vetted {
        let timeframes: BTreeMap<String, Timeframe> =
            BTreeMap::from([("entry".to_string(), source_timeframe)]);
        let series = db::loading::load_timeframe_series(
            database.pool(),
            &symbol,
            &timeframes,
            from_ns,
            to_ns,
            source_timeframe,
        )
        .await?;
        db::loading::warn_about_short_series(&series, &timeframes, from_ns, to_ns);
        let candles = series.get("entry").ok_or_else(|| {
            ApiError::internal("the Pine-Lite backtest series is missing its entry timeframe")
        })?;
        let mut strategy_header = header.strategy.unwrap_or_default();
        if let Some(commission_bps) = request.commission_bps {
            strategy_header.commission_type = pine_lite::sim::CommissionType::Percent;
            strategy_header.commission_value = commission_bps / 100.0;
        }
        strategy_header.slippage_pct = request.slippage_bps / 100.0;
        let output = pine_lite::run_with_overrides(
            &script,
            candles,
            &pine_lite::Inputs::default(),
            pine_lite::sim::StrategyExecutionOverrides {
                commission_type: request
                    .commission_bps
                    .map(|_| pine_lite::sim::CommissionType::Percent),
                commission_value: request.commission_bps.map(|bps| bps / 100.0),
                slippage_pct: Some(request.slippage_bps / 100.0),
            },
        )
        .map_err(|e| {
            ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "BACKTEST_FAILED",
                e.to_string(),
            )
        })?;
        let simulation = output.simulation.ok_or_else(|| {
            ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "BACKTEST_FAILED",
                "the Pine-Lite source did not produce a strategy simulation",
            )
        })?;
        let stats = simulation.report;
        let equity_curve: Vec<f64> = simulation
            .equity
            .iter()
            .map(|equity| equity - strategy_header.initial_capital)
            .collect();
        let orders: Vec<_> = simulation
            .orders
            .iter()
            .map(|order| {
                serde_json::json!({
                    "bar": order.bar,
                    "kind": match order.kind {
                        pine_lite::sim::OrderKind::Entry => "entry",
                        pine_lite::sim::OrderKind::Exit => "exit",
                        pine_lite::sim::OrderKind::Stop => "stop",
                        pine_lite::sim::OrderKind::Limit => "limit",
                        pine_lite::sim::OrderKind::Close => "close",
                    },
                    "direction": if order.long { "long" } else { "short" },
                    "qty": order.qty,
                    "price": order.price,
                    "stop": order.stop,
                    "pnl": order.pnl,
                })
            })
            .collect();
        let max_drawdown = equity_curve
            .iter()
            .fold((0.0_f64, 0.0_f64), |(peak, drawdown), equity| {
                let peak = peak.max(*equity);
                (peak, drawdown.max(peak - equity))
            })
            .1;
        let commission_bps = (strategy_header.commission_type
            == pine_lite::sim::CommissionType::Percent)
            .then_some(strategy_header.commission_value * 100.0);
        let report = serde_json::json!({
            "representation": "pine-lite",
            "engine": "pine-lite-v1",
            "candles_processed": candles.len(),
            "trades": [],
            "total_trades": stats.total_trades,
            "win_rate": stats.win_rate,
            "profit_factor": stats.profit_factor,
            "net_profit": stats.net_profit,
            "max_drawdown": max_drawdown,
            "equity_curve": equity_curve,
            "orders": orders,
            "notes": output.notes,
            "assumptions": {
                "commission_type": match strategy_header.commission_type {
                    pine_lite::sim::CommissionType::Percent => "percent",
                    pine_lite::sim::CommissionType::Absolute => "absolute",
                },
                "commission_value": strategy_header.commission_value,
                "commission_unit": match strategy_header.commission_type {
                    pine_lite::sim::CommissionType::Percent => "percent per side",
                    pine_lite::sim::CommissionType::Absolute => "account currency per side",
                },
                "commission_bps": commission_bps,
                "slippage_bps": request.slippage_bps,
                "return_units": "account currency; non-compounding; curve is cumulative P&L",
                "ambiguous_bar": "bar-level stop/target ordering follows the Pine-Lite simulator",
            },
        });
        let equity = equity_plot(&report);
        (report, equity)
    } else {
        let source = serde_json::to_string(&row.document)
            .map_err(|e| ApiError::internal(format!("the stored document is not readable: {e}")))?;
        let validated = validate_source(&source)?;
        let document = validated.document();

        let series = db::loading::load_timeframe_series(
            database.pool(),
            &symbol,
            &document.timeframes,
            from_ns,
            to_ns,
            source_timeframe,
        )
        .await?;
        db::loading::warn_about_short_series(&series, &document.timeframes, from_ns, to_ns);

        let input = ReplayInput::new(document, series)?;
        let mut engine =
            StrategyEngine::new(&validated, RuntimeConfig::default()).map_err(|e| {
                ApiError::coded(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "STRATEGY_NOT_RUNNABLE",
                    e.to_string(),
                )
            })?;

        let report = run_backtest(&mut engine, &input, &replay_config)?;
        let report_json = serde_json::to_value(&report)
            .map_err(|e| ApiError::internal(format!("could not serialize the report: {e}")))?;
        let equity = equity_plot(&report_json);
        (report_json, equity)
    };

    let backtest_id = db::strategies::create_backtest(
        database.pool(),
        row.id,
        &symbol,
        from_ns,
        to_ns - 1,
        &report_json,
    )
    .await?;

    // Observed after the report is stored, not after `run_backtest` returns.
    // The replay is not the whole cost: loading six months of five-minute
    // candles and writing the report are both database work, and a duration
    // that stopped at the replay would report a fast backtest that took ten
    // seconds of wall clock to answer.
    state.metrics.observe(
        observability::metrics::BACKTEST_DURATION,
        "Backtest duration in seconds",
        &observability::metrics::Labels::none(),
        started.elapsed().as_secs_f64(),
    );
    state.metrics.count(
        observability::metrics::BACKTEST_COMPLETED,
        "Backtests that produced a report",
        &observability::metrics::Labels::none(),
    );

    Ok((
        StatusCode::CREATED,
        Json(BacktestResponse {
            id: backtest_id.to_string(),
            strategy_id: row.id.to_string(),
            symbol,
            from: from_ns,
            to: to_ns - 1,
            created_at: now_ns(),
            equity_plot: equity,
            report: report_json,
        }),
    ))
}

/// `GET /backtests/{id}`
///
/// # Errors
/// 404 when the backtest is not the caller's.
pub async fn get_backtest(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
) -> Result<Json<BacktestResponse>, ApiError> {
    let database = database(&state)?;
    let id = parse_id(&id, "backtest")?;
    let row = db::strategies::get_backtest(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such backtest"))?;
    Ok(Json(row.into()))
}

/// One field a condition may read.
#[derive(Debug, Serialize)]
pub struct SchemaField {
    /// Canonical name, as written in a condition.
    pub name: &'static str,
    /// What it evaluates to: `number`, `string` or `bool`.
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// Whether it reads the open position rather than the market.
    ///
    /// Position fields are absent while flat, and a comparison against an
    /// absent value is false -- so a client knows not to offer `stop_price` on
    /// an entry condition and expect it to mean anything.
    pub position_scoped: bool,
}

/// One helper function a condition may call.
#[derive(Debug, Serialize)]
pub struct SchemaFunc {
    /// Name as written in a condition.
    pub name: &'static str,
    /// Inclusive argument count.
    pub arity: [usize; 2],
    /// What the call evaluates to.
    #[serde(rename = "returns")]
    pub return_type: &'static str,
    /// The type each argument must have, ignoring optional trailing ones.
    pub param_types: Vec<&'static str>,
}

/// One property a condition may read off a concept the document declared.
#[derive(Debug, Serialize)]
pub struct SchemaConceptPart {
    /// Name as written in a condition: `concepts.<concept>.<part>`.
    pub name: &'static str,
    /// What it evaluates to: `number` or `bool`.
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// What it reads, in one line, for a builder tooltip.
    pub reads: &'static str,
}

/// The concept language: what a document may define, and what it may read back.
///
/// Every other part of this response enumerates a closed vocabulary. This one
/// does not, and cannot: a concept is a measurement the *client* defines, so
/// what is served here is the shape of a definition -- the selectors a band edge
/// may be measured from, the comparisons a requirement may use, the bounds on
/// the window -- rather than a list of concepts.
///
/// It is derived from `analytics_core::concepts` and `strategy_dsl::expr` for
/// the same reason the rest is derived rather than hand-listed: a selector added
/// in Rust has to appear in the builder with no JS change, and the builder must
/// not be able to offer a concept the validator then rejects.
#[derive(Debug, Serialize)]
pub struct SchemaConcepts {
    /// Every property a condition may read off a concept.
    pub parts: Vec<SchemaConceptPart>,
    /// Every candle value a band edge may be measured from.
    pub selectors: Vec<&'static str>,
    /// Every comparison a `require` entry may use.
    pub ops: Vec<&'static str>,
    /// Inclusive bounds on `window`: how many candles a pattern spans.
    pub window: [usize; 2],
    /// Largest number of concepts one document may declare.
    pub max_concepts: usize,
    /// Every value a concept's `side` accepts.
    pub sides: Vec<&'static str>,
}

/// The vocabulary a document may use.
///
/// The visual builder is a set of dropdowns over this list. Serving it rather
/// than letting the client keep its own copy is the whole point: a new field in
/// `expr::Field` shows up in the builder without anyone remembering to add it a
/// second time, and the builder cannot offer a condition the validator then
/// rejects.
#[derive(Debug, Serialize)]
pub struct SchemaResponse {
    /// Every field a condition may read.
    pub fields: Vec<SchemaField>,
    /// Every helper function a condition may call.
    pub funcs: Vec<SchemaFunc>,
    /// Every comparison operator.
    pub operators: Vec<&'static str>,
    /// Every stop rule, with the parameters each takes.
    pub stops: Vec<strategy_dsl::schema::StopKind>,
    /// Every take-profit calculation.
    pub take_profit_types: Vec<&'static str>,
    /// Every value `kind` accepts.
    pub document_kinds: Vec<&'static str>,
    /// Every value a declared timeframe accepts.
    pub timeframes: Vec<&'static str>,
    /// Every value `entry.direction` accepts.
    pub directions: Vec<&'static str>,
    /// The concept language, for the builder's concept editor.
    pub concepts: SchemaConcepts,
}

/// `GET /strategies/schema`
///
/// The condition vocabulary and the enumerated values a document accepts.
/// Unauthenticated: it is a description of the schema, derived entirely from
/// `strategy-dsl`, and it names nothing about any user.
pub async fn schema() -> Json<SchemaResponse> {
    use strategy_dsl::expr::{CompareOp, ALL_FIELDS, ALL_FUNCS};
    use strategy_dsl::schema::{Direction, DocumentKind, TakeProfitKind, ALL_STOP_KINDS};

    Json(SchemaResponse {
        fields: ALL_FIELDS
            .iter()
            .map(|f| SchemaField {
                name: f.name(),
                kind: f.type_of().name(),
                position_scoped: f.is_position_scoped(),
            })
            .collect(),
        funcs: ALL_FUNCS
            .iter()
            .map(|f| SchemaFunc {
                name: f.name(),
                arity: [f.arity().0, f.arity().1],
                return_type: f.return_type().name(),
                param_types: f.param_types().iter().map(|t| t.name()).collect(),
            })
            .collect(),
        operators: CompareOp::ALL.iter().map(|op| op.symbol()).collect(),
        stops: ALL_STOP_KINDS.to_vec(),
        take_profit_types: TakeProfitKind::ALL.iter().map(|k| k.name()).collect(),
        document_kinds: DocumentKind::ALL.iter().map(|k| k.as_str()).collect(),
        timeframes: analytics_core::Timeframe::all()
            .iter()
            .map(|t| t.as_str())
            .collect(),
        directions: Direction::ALL.iter().map(|d| d.name()).collect(),
        concepts: SchemaConcepts {
            parts: strategy_dsl::expr::ConceptPart::ALL
                .iter()
                .map(|p| SchemaConceptPart {
                    name: p.name(),
                    kind: p.type_of().name(),
                    reads: p.description(),
                })
                .collect(),
            selectors: analytics_core::concepts::Selector::NAMES.to_vec(),
            ops: analytics_core::concepts::Compare::ALL
                .iter()
                .map(|op| op.name())
                .collect(),
            window: [
                analytics_core::concepts::MIN_WINDOW,
                analytics_core::concepts::MAX_WINDOW,
            ],
            max_concepts: strategy_dsl::validator::Limits::default().max_concepts,
            sides: analytics_core::Side::ALL.iter().map(|s| s.name()).collect(),
        },
    })
}

/// `GET /strategies/{id}/backtests`
///
/// # Errors
/// 404 when the strategy is not the caller's.
pub async fn list_backtests(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
) -> Result<Json<Vec<BacktestResponse>>, ApiError> {
    let database = database(&state)?;
    let id = parse_id(&id, "strategy")?;
    // Confirm the strategy exists and is the caller's before listing: an empty
    // list for someone else's strategy would look like "it has no backtests".
    if db::strategies::get_strategy(database.pool(), user.user_id, id)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found("no such strategy"));
    }
    let rows =
        db::strategies::list_backtests(database.pool(), user.user_id, id, DEFAULT_LIMIT).await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

fn parse_id(raw: &str, what: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| {
        ApiError::bad_request("ID_INVALID", format!("`{raw}` is not a valid {what} id"))
    })
}

/// Parse `YYYY-MM-DD` into unix nanoseconds at 00:00 UTC.
fn parse_date_ns(date: &str) -> Result<i64, ApiError> {
    let parsed = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").map_err(|_| {
        ApiError::bad_request(
            "DATE_INVALID",
            format!("`{date}` is not a date; expected YYYY-MM-DD"),
        )
    })?;
    let midnight = parsed.and_hms_opt(0, 0, 0).ok_or_else(|| {
        ApiError::bad_request("DATE_INVALID", format!("`{date}` has no midnight"))
    })?;
    Ok(midnight.and_utc().timestamp() * 1_000_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_parses_to_midnight_utc() {
        assert_eq!(parse_date_ns("1970-01-01").unwrap(), 0);
        // 2026-03-13T00:00:00Z, the start of the reference backtest window.
        assert_eq!(
            parse_date_ns("2026-03-13").unwrap(),
            1_773_360_000_000_000_000
        );
    }

    #[test]
    fn a_bad_date_is_a_400_with_a_code() {
        for bad in ["", "13-03-2026", "2026/03/13", "yesterday", "2026-13-01"] {
            let err = parse_date_ns(bad).expect_err(&format!("accepted {bad:?}"));
            assert_eq!(err.status(), StatusCode::BAD_REQUEST);
            assert_eq!(err.code(), "DATE_INVALID");
        }
    }

    #[test]
    fn a_bad_id_is_a_400_not_a_404() {
        // A malformed id is a client bug, not a missing resource, and the two
        // deserve different codes.
        let err = parse_id("not-a-uuid", "strategy").expect_err("must refuse");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
        assert_eq!(err.code(), "ID_INVALID");
    }

    #[test]
    fn an_over_long_document_is_refused_before_it_is_parsed() {
        let huge = "x".repeat(MAX_SOURCE_BYTES + 1);
        let err = validate_source(&huge).expect_err("must refuse");
        assert_eq!(err.code(), "STRATEGY_TOO_LARGE");
    }

    #[test]
    fn a_document_that_parses_but_does_not_validate_is_422() {
        // Parses -- every field serde requires is present -- but has no `entry`
        // block, so it fails *validation* rather than parsing. The distinction
        // matters to a client: one means "fix this field", the other means
        // "this is not a strategy document".
        let err = validate_source(
            "name: x\nversion: '1'\nkind: strategy\nmarket: BTCUSDT\n\
             timeframes:\n  entry: 5m\nrisk:\n  max_risk_pct: 1.0\n  \
             stop: {kind: below_recent_low, bars: 20}\n",
        )
        .expect_err("must fail");
        assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(err.code(), "STRATEGY_VALIDATION_FAILED");
    }

    #[test]
    fn a_document_missing_required_fields_is_a_parse_error() {
        // The other half of the distinction, pinned so the two cannot quietly
        // collapse into one code.
        let err =
            validate_source("name: x\nversion: '1'\nkind: strategy\n").expect_err("must fail");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
        assert_eq!(err.code(), "STRATEGY_PARSE_FAILED");
    }

    /// A stored report as `db` hands it back: raw JSONB.
    fn stored(extra: serde_json::Value) -> serde_json::Value {
        let mut report = serde_json::json!({
            "strategy": "Route test strategy", "symbol": "BTCUSDT",
            "total_trades": 3, "net_return_pct": 2.0,
        });
        if let Some(extra) = extra.as_object() {
            for (key, value) in extra {
                report[key] = value.clone();
            }
        }
        report
    }

    #[test]
    fn a_stored_run_with_a_curve_comes_back_as_points_the_panel_can_draw() {
        let plot = equity_plot(&stored(serde_json::json!({
            "equity_curve": [1.0, 3.0, 2.0],
        })))
        .expect("a run with trades has a curve");

        // The run started flat, so the curve does too: one point per trade plus
        // the origin, and the origin is the one carrying zero.
        assert_eq!(plot.points.len(), 4);
        assert_eq!(plot.points[0].value, 0.0);
        assert_eq!(plot.points[0].x, 0.0);
        assert_eq!(plot.points.last().expect("a last point").value, 2.0);
        assert_eq!(plot.max, 3.0);
        assert_eq!(plot.min, 0.0);
    }

    #[test]
    fn a_run_stored_before_the_curve_existed_has_nothing_to_draw() {
        // This is a real document a deployment already holds: `report` is
        // JSONB, and the field was added after runs were stored. It must not
        // fail -- the panel just has no curve for that run.
        assert!(equity_plot(&stored(serde_json::json!({}))).is_none());
    }

    #[test]
    fn a_run_that_never_traded_has_nothing_to_draw() {
        // An empty curve is stored, not a missing one, and an empty plot would
        // be a panel drawing nothing at a size it cannot compute.
        assert!(equity_plot(&stored(serde_json::json!({ "equity_curve": [] }))).is_none());
    }
}
