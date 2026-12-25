//! Authenticated persistence endpoints for AI-generated indicator workspaces.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::Json;
use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use trading_engine::Decisions;
use uuid::Uuid;

use crate::auth::UserContext;
use crate::billing::{
    enforce_usage, UsageMetric, CREDIT_REVIEW, CREDIT_STRATEGY_GENERATION, CREDIT_WORKSPACE_TURN,
};
use crate::error::ApiError;
use crate::extract::ApiJson;
use crate::venue_routes;
use crate::AppState;

const DEFAULT_LIMIT: i64 = 50;

/// Body of `POST /indicator-workspaces`.
#[derive(Debug, Deserialize)]
pub struct CreateWorkspaceBody {
    /// Human-readable workspace name.
    pub name: String,
    /// Chart market, e.g. BTCUSDT.
    pub symbol: String,
    /// Primary chart timeframe.
    pub timeframe: String,
}

/// A revision produced by the workspace AI after it has generated and previewed
/// source. The client may display it but cannot mark an invalid preview active.
#[derive(Debug, Deserialize)]
pub struct CreateRevisionBody {
    pub parent_revision_id: Option<Uuid>,
    pub source: String,
    pub summary: String,
    pub change_summary: String,
    pub preview: chart_engine::IndicatorOutput,
}

/// What a script's preview run counted. Rendered as the chat's stats card.
/// (`simulation_note` holds an allocated String, so this is Clone, not Copy.)
#[derive(Debug, Clone, Serialize)]
pub struct ScriptPreviewStats {
    /// The preview window's length, in whole days.
    pub window_days: i64,
    /// Bars the script ran over.
    pub bars: usize,
    /// `plot()` series drawn.
    pub plots: usize,
    /// `hline()` levels.
    pub levels: usize,
    /// `plotshape()`/`plotchar()` markers.
    pub shapes: usize,
    /// VM drawing objects plus structured polylines, line fills, and tables.
    pub drawing_objects: usize,
    /// Active `box.new` / `box.new_time` objects.
    pub boxes: usize,
    /// Active `label.new` / `label.new_time` objects.
    pub labels: usize,
    /// Whether the script exceeded the drawing-object limit.
    pub objects_truncated: bool,
    /// Whether the script draws on the price pane.
    pub overlays: usize,
    /// Strategy execution (docs/24 S1): the run simulated a strategy.
    pub strategy: bool,
    /// Closed trades the simulation produced.
    pub trades: usize,
    /// Net profit of the simulated account.
    pub net_profit: f64,
    /// Peak-to-trough drawdown, as a fraction of the equity peak.
    pub max_drawdown: f64,
    /// `alert(...)` events the run fired.
    #[serde(default)]
    pub alerts: usize,
    /// docs/24 S3: non-fatal warning when a strategy simulated ZERO fills --
    /// the run is valid, but nothing traded. Rides the stats card and the
    /// chat row so the user (and the repair loop's next round) sees it.
    pub simulation_note: Option<String>,
}

/// Body of `POST /indicator-workspaces/{id}/messages`.
#[derive(Debug, Deserialize)]
pub struct CreateMessageBody {
    /// The client instruction for the next indicator revision.
    pub content: String,
    /// Optional skill to pin while Bedrock generates the underlying DSL.
    pub skill_id: Option<String>,
    /// Optional screenshots to read the indicator off -- the "start anywhere"
    /// path. Bounded; see `MAX_MESSAGE_IMAGES`.
    #[serde(default)]
    pub images: Vec<MessageImage>,
    /// Optional document describing the indicator -- a book chapter, a paper,
    /// notes. One per message; extracted and bounded before the model reads.
    #[serde(default)]
    pub document: Option<MessageDocument>,
}

/// The most images one workspace message may carry.
///
/// A chart draft is one image; two is generous. More than four is somebody
/// stuffing the request, and each image is real base64 in the LLM context.
const MAX_MESSAGE_IMAGES: usize = 4;

/// The media types the provider accepts -- the agent's own list, by reference
/// rather than by copy, so the two cannot drift.
const MESSAGE_IMAGE_TYPES: &[&str] = &ai_agent::chart_context::SCREENSHOT_MEDIA_TYPES;

/// A durable workspace message.
#[derive(Debug, Serialize)]
pub struct MessageResponse {
    pub id: String,
    pub role: String,
    pub kind: String,
    pub content: String,
    pub payload: serde_json::Value,
    pub created_at: i64,
}

/// Result of one Bedrock-backed workspace turn.
#[derive(Debug, Serialize)]
pub struct WorkspaceTurnResponse {
    pub user_message: MessageResponse,
    pub assistant_message: MessageResponse,
    pub revision: RevisionResponse,
    pub strategy_id: String,
}

impl From<db::IndicatorWorkspaceMessageRow> for MessageResponse {
    fn from(row: db::IndicatorWorkspaceMessageRow) -> Self {
        Self {
            id: row.id.to_string(),
            role: row.role,
            kind: row.kind,
            content: row.content,
            payload: row.payload,
            created_at: row.created_at,
        }
    }
}

/// A client-facing alert preference response.
#[derive(Debug, Serialize)]
pub struct AlertPreferenceResponse {
    pub event_name: String,
    pub enabled: bool,
    pub channels: serde_json::Value,
}

impl From<db::IndicatorAlertPreference> for AlertPreferenceResponse {
    fn from(row: db::IndicatorAlertPreference) -> Self {
        Self {
            event_name: row.event_name,
            enabled: row.enabled,
            channels: row.channels,
        }
    }
}

/// An image attached to a workspace message.
///
/// Base64 data only: the shell reads the file itself and sends bytes, the
/// same way `agent_routes` takes screenshots from the chart capture.
#[derive(Debug, Clone, Deserialize)]
pub struct MessageImage {
    /// Media type. Only what the provider accepts travels further.
    pub media_type: String,
    /// Base64-encoded image bytes.
    pub data: String,
}

/// A document attached to a workspace message: the PDF or notes that describe
/// the indicator to build. Bytes as base64; the text is extracted and bounded
/// by `documents::prepare` before the model sees a word of it.
#[derive(Debug, Clone, Deserialize)]
pub struct MessageDocument {
    /// The file's name; its extension chooses the reader.
    pub name: String,
    /// Base64-encoded file bytes.
    pub data_base64: String,
}

/// Body of the alert preference endpoint.
#[derive(Debug, Deserialize)]
pub struct SetAlertBody {
    pub revision_id: Uuid,
    pub event_name: String,
    pub enabled: bool,
    #[serde(default = "default_channels")]
    pub channels: serde_json::Value,
}

fn default_channels() -> serde_json::Value {
    serde_json::json!([])
}

/// Body of the revision-pinned bot draft endpoint.
#[derive(Debug, Deserialize)]
pub struct CreateBotDraftBody {
    pub revision_id: Uuid,
    pub strategy_id: Uuid,
    pub backtest_id: Option<Uuid>,
    #[serde(default = "default_mode")]
    pub mode: String,
    pub venue: Option<String>,
    #[serde(default = "default_risk")]
    pub risk: serde_json::Value,
}

fn default_mode() -> String {
    "paper".to_string()
}
fn default_risk() -> serde_json::Value {
    serde_json::json!({})
}

/// A revision-pinned bot draft.
#[derive(Debug, Serialize)]
pub struct BotDraftResponse {
    pub id: String,
    pub revision_id: String,
    pub strategy_id: String,
    pub backtest_id: Option<String>,
    pub mode: String,
    pub venue: Option<String>,
    pub risk: serde_json::Value,
    pub status: String,
    pub created_at: i64,
}

impl From<db::IndicatorBotDraftRow> for BotDraftResponse {
    fn from(row: db::IndicatorBotDraftRow) -> Self {
        Self {
            id: row.id.to_string(),
            revision_id: row.revision_id.to_string(),
            strategy_id: row.strategy_id.to_string(),
            backtest_id: row.backtest_id.map(|id| id.to_string()),
            mode: row.mode,
            venue: row.venue,
            risk: row.risk,
            status: row.status,
            created_at: row.created_at,
        }
    }
}

/// An owned workspace as a client sees it.
#[derive(Debug, Serialize)]
pub struct WorkspaceResponse {
    pub id: String,
    pub name: String,
    pub symbol: String,
    pub timeframe: String,
    pub memory: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_revision_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<db::IndicatorWorkspaceRow> for WorkspaceResponse {
    fn from(row: db::IndicatorWorkspaceRow) -> Self {
        Self {
            id: row.id.to_string(),
            name: row.name,
            symbol: row.symbol,
            timeframe: row.timeframe,
            memory: row.memory,
            active_revision_id: row.active_revision_id.map(|id| id.to_string()),
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// A source revision. Source remains read-only because this route only reads it.
#[derive(Debug, Serialize)]
pub struct RevisionResponse {
    pub id: String,
    pub revision_number: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_revision_id: Option<String>,
    pub source: String,
    pub summary: String,
    pub change_summary: String,
    pub validation: serde_json::Value,
    pub preview: serde_json::Value,
    pub status: String,
    pub created_at: i64,
}

impl From<db::IndicatorRevisionRow> for RevisionResponse {
    fn from(row: db::IndicatorRevisionRow) -> Self {
        Self {
            id: row.id.to_string(),
            revision_number: row.revision_number,
            parent_revision_id: row.parent_revision_id.map(|id| id.to_string()),
            source: row.source,
            summary: row.summary,
            change_summary: row.change_summary,
            validation: row.validation,
            preview: row.preview,
            status: row.status,
            created_at: row.created_at,
        }
    }
}

fn database(state: &AppState) -> Result<&std::sync::Arc<db::Database>, ApiError> {
    state.db.as_ref().ok_or_else(|| {
        ApiError::unavailable("no database configured; indicator workspaces cannot be stored")
    })
}

/// `GET /indicator-workspaces`.
pub async fn list(
    State(state): State<AppState>,
    user: UserContext,
) -> Result<Json<Vec<WorkspaceResponse>>, ApiError> {
    let rows = db::list_indicator_workspaces(database(&state)?.pool(), user.user_id, DEFAULT_LIMIT)
        .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// `POST /indicator-workspaces`.
pub async fn create(
    State(state): State<AppState>,
    user: UserContext,
    ApiJson(body): ApiJson<CreateWorkspaceBody>,
) -> Result<(StatusCode, Json<WorkspaceResponse>), ApiError> {
    for (field, value) in [
        ("name", &body.name),
        ("symbol", &body.symbol),
        ("timeframe", &body.timeframe),
    ] {
        if value.trim().is_empty() {
            return Err(ApiError::bad_request(
                "WORKSPACE_FIELD_REQUIRED",
                format!("{field} must not be empty"),
            ));
        }
    }
    let database = database(&state)?;
    let id = db::create_indicator_workspace(
        database.pool(),
        user.user_id,
        &body.name,
        &body.symbol.to_uppercase(),
        &body.timeframe,
        &serde_json::json!({}),
    )
    .await?;
    let row = db::get_indicator_workspace(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::internal("new indicator workspace was not readable"))?;
    Ok((StatusCode::CREATED, Json(row.into())))
}

/// `GET /indicator-workspaces/{id}/revisions`.
pub async fn revisions(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<RevisionResponse>>, ApiError> {
    let database = database(&state)?;
    if db::get_indicator_workspace(database.pool(), user.user_id, id)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found("indicator workspace not found"));
    }
    let rows =
        db::list_indicator_revisions(database.pool(), user.user_id, id, DEFAULT_LIMIT).await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// `POST /indicator-workspaces/{id}/revisions`.
///
/// This is the gate between AI generation and chart attachment: output is
/// validated server-side and a refused result is persisted for explanation but
/// cannot replace the workspace's attached revision.
pub async fn create_revision(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
    ApiJson(body): ApiJson<CreateRevisionBody>,
) -> Result<(StatusCode, Json<RevisionResponse>), ApiError> {
    if body.source.trim().is_empty()
        || body.summary.trim().is_empty()
        || body.change_summary.trim().is_empty()
    {
        return Err(ApiError::bad_request(
            "INDICATOR_REVISION_FIELD_REQUIRED",
            "source, summary and change_summary must not be empty",
        ));
    }
    // The source itself must parse as a strategy document: a revision is a
    // runnable unit, and storing YAML the engine will refuse would turn the
    // code panel into a place where broken documents look saved. The failure
    // is a 422 naming the validator's first issue, which the editor shows.
    let source_valid = strategy_dsl::parse_and_validate(&body.source);
    let database = database(&state)?;
    let valid = match (&source_valid, body.preview.validate()) {
        (Err(err), _) => Err(err.to_string()),
        (Ok(_), preview) => preview,
    };
    let (status, validation) = match valid {
        Ok(()) => (
            "validated",
            serde_json::json!({"valid": true, "engine": "indicator-output-v1"}),
        ),
        Err(reason) => (
            "rejected",
            serde_json::json!({"valid": false, "reason": reason, "engine": "indicator-output-v1"}),
        ),
    };
    let preview = serde_json::to_value(&body.preview)
        .map_err(|e| ApiError::internal(format!("could not store indicator preview: {e}")))?;
    let row = db::create_indicator_revision(
        database.pool(),
        user.user_id,
        id,
        body.parent_revision_id,
        &body.source,
        &body.summary,
        &body.change_summary,
        &validation,
        &preview,
        status,
    )
    .await?
    .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    Ok((StatusCode::CREATED, Json(row.into())))
}

/// Body of `POST /indicator-workspaces/{id}/concept-compositions`.
#[derive(Debug, Deserialize)]
pub struct CreateConceptCompositionBody {
    /// The indicator's trader-facing name.
    pub name: String,
    /// A short explanation shown in revision history.
    pub summary: String,
    /// The adjusted registry concept states to combine as one chart layer.
    pub states: Vec<chart_engine::RegistryIndicatorConcept>,
}

/// Persist a composed set of trader-owned registry concept states as an
/// immutable, live indicator revision.
pub async fn create_concept_composition(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
    ApiJson(body): ApiJson<CreateConceptCompositionBody>,
) -> Result<(StatusCode, Json<RevisionResponse>), ApiError> {
    let name = body.name.trim();
    let summary = body.summary.trim();
    if name.is_empty() || name.len() > 80 || summary.is_empty() || summary.len() > 280 {
        return Err(ApiError::bad_request(
            "CONCEPT_COMPOSITION_INVALID",
            "name must be 1..=80 characters and summary 1..=280 characters",
        ));
    }
    if body.states.is_empty() || body.states.len() > chart_engine::MAX_REGISTRY_CONCEPTS {
        return Err(ApiError::bad_request(
            "CONCEPT_COMPOSITION_INVALID",
            format!(
                "choose between 1 and {} concept states",
                chart_engine::MAX_REGISTRY_CONCEPTS
            ),
        ));
    }

    let mut seen_ids = std::collections::BTreeSet::new();
    let mut seen_concepts = std::collections::BTreeSet::new();
    for (index, state) in body.states.iter().enumerate() {
        if state.state_id.trim().is_empty() || state.state_id.len() > 80 {
            return Err(ApiError::bad_request(
                "CONCEPT_COMPOSITION_INVALID",
                format!("states[{index}].state_id must be 1..=80 characters"),
            ));
        }
        if !seen_ids.insert(state.state_id.as_str()) {
            return Err(ApiError::bad_request(
                "CONCEPT_COMPOSITION_INVALID",
                format!("state id `{}` is duplicated", state.state_id),
            ));
        }
        if !seen_concepts.insert(state.concept_id.as_str()) {
            return Err(ApiError::bad_request(
                "CONCEPT_COMPOSITION_INVALID",
                format!(
                    "concept `{}` can appear only once in this composition",
                    state.concept_id
                ),
            ));
        }
        market_data::concepts::concept_version(&state.concept_id, &state.concept_version)
            .ok_or_else(|| {
                ApiError::bad_request(
                    "CONCEPT_VERSION_UNAVAILABLE",
                    format!(
                        "{} version {} is not present in the current or archived concept registry",
                        state.concept_id, state.concept_version
                    ),
                )
            })?;
        if state.alias.trim().is_empty() || state.alias.len() > 80 || state.description.len() > 240
        {
            return Err(ApiError::bad_request(
                "CONCEPT_COMPOSITION_INVALID",
                format!("states[{index}] alias must be 1..=80 characters and description at most 240 characters"),
            ));
        }
        let mut parameters = market_data::composer::ParameterMap::new();
        parameters.insert(
            state.concept_id.clone(),
            state.parameters.clone().into_iter().collect(),
        );
        let versions = std::collections::HashMap::from([(
            state.concept_id.clone(),
            state.concept_version.clone(),
        )]);
        if let Some(error) =
            market_data::composer::validate_parameters_for_versions(&parameters, &versions)
                .into_iter()
                .next()
        {
            return Err(ApiError::bad_request(
                "PARAMS_INVALID",
                format!("{}: {}", error.path, error.message),
            ));
        }
    }
    let preview = chart_engine::IndicatorOutput {
        revision_id: format!("registry-concept-composition:{}", Uuid::new_v4()),
        name: Some(name.to_string()),
        registry_concepts: body.states,
        ..chart_engine::IndicatorOutput::default()
    };
    preview
        .validate()
        .map_err(|reason| ApiError::bad_request("CONCEPT_COMPOSITION_INVALID", reason))?;

    let database = database(&state)?;
    let workspace = db::get_indicator_workspace(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    let available = market_data::concepts::available_for(&workspace.symbol);
    if let Some(missing) = preview
        .registry_concepts
        .iter()
        .find(|state| !available.iter().any(|spec| spec.id == state.concept_id))
    {
        return Err(ApiError::bad_request(
            "CONCEPT_UNAVAILABLE",
            format!(
                "{} requires market inputs unavailable for {}",
                missing.concept_id, workspace.symbol
            ),
        ));
    }
    let yaml_name = serde_json::to_string(name)
        .map_err(|error| ApiError::internal(format!("could not encode indicator name: {error}")))?;
    let yaml_market = serde_json::to_string(&workspace.symbol).map_err(|error| {
        ApiError::internal(format!("could not encode indicator market: {error}"))
    })?;
    let yaml_timeframe = serde_json::to_string(&workspace.timeframe).map_err(|error| {
        ApiError::internal(format!("could not encode indicator timeframe: {error}"))
    })?;
    let source = format!(
        "name: {yaml_name}\nversion: '1'\nkind: indicator\nmarket: {yaml_market}\ntimeframes:\n  entry: {yaml_timeframe}\n",
    );
    strategy_dsl::parse_and_validate(&source)
        .map_err(|error| ApiError::bad_request("CONCEPT_COMPOSITION_INVALID", error.to_string()))?;
    let preview_json = serde_json::to_value(&preview).map_err(|error| {
        ApiError::internal(format!(
            "could not store concept indicator preview: {error}"
        ))
    })?;
    let validation = serde_json::json!({
        "valid": true,
        "engine": "registry-concepts-v1",
        "representation": "registry-concepts",
        "state_count": preview.registry_concepts.len(),
    });
    let revision = db::create_indicator_revision(
        database.pool(),
        user.user_id,
        id,
        workspace.active_revision_id,
        &source,
        summary,
        "Composed trader-owned concept states",
        &validation,
        &preview_json,
        "validated",
    )
    .await?
    .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    Ok((StatusCode::CREATED, Json(revision.into())))
}

/// `GET /indicator-workspaces/{id}/messages`.
pub async fn messages(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<MessageResponse>>, ApiError> {
    let rows = db::list_indicator_workspace_messages(
        database(&state)?.pool(),
        user.user_id,
        id,
        DEFAULT_LIMIT,
    )
    .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// `POST /indicator-workspaces/{id}/messages`.
///
/// Stores the user's instruction before asking Bedrock, so a provider failure is
/// visible in the durable transcript rather than silently disappearing.
pub async fn create_message(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
    ApiJson(body): ApiJson<CreateMessageBody>,
) -> Result<(StatusCode, Json<WorkspaceTurnResponse>), ApiError> {
    run_workspace_turn(state, user, id, body, None).await
}

/// `POST /indicator-workspaces/{id}/messages/stream` (docs/36).
///
/// The same pipeline as [`create_message`], with the *work* streamed as SSE
/// while it happens -- drafting attempts, vet complaints going back for
/// repair, the preview replay -- then one `done` event carrying exactly the
/// payload the plain route returns, or one `error` event carrying the plain
/// route's error body and status. Once streaming starts the HTTP status is
/// 200, so the `error` event is the error channel; a rejection that happens
/// before streaming (malformed JSON, auth) is still an ordinary HTTP error,
/// which is how the shell decides between stream and fallback.
pub async fn create_message_stream(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
    ApiJson(body): ApiJson<CreateMessageBody>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (tx, rx) = futures::channel::mpsc::unbounded::<crate::pine_codegen::GenerationEvent>();
    let task = tokio::spawn(run_workspace_turn(state, user, id, body, Some(tx)));
    let progress = rx.map(|event| {
        Ok(event_frame(
            "progress",
            serde_json::to_value(&event).unwrap_or_default(),
        ))
    });
    let final_frame = futures::stream::once(async move {
        let frame = match task.await {
            Ok(Ok((_, Json(response)))) => {
                event_frame("done", serde_json::to_value(&response).unwrap_or_default())
            }
            Ok(Err(err)) => {
                // The plain route's own error shape rides along, so the
                // shell's message is the one the plain path would have shown.
                let response = err.into_response();
                let status = response.status().as_u16();
                let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                    .await
                    .unwrap_or_default();
                let body = String::from_utf8_lossy(&bytes).into_owned();
                event_frame(
                    "error",
                    serde_json::json!({ "status": status, "body": body }),
                )
            }
            Err(join) => event_frame(
                "error",
                serde_json::json!({ "status": 500, "body": format!("the generation task failed: {join}") }),
            ),
        };
        Ok(frame)
    });
    Sse::new(progress.chain(final_frame)).keep_alive(
        KeepAlive::new()
            .interval(std::time::Duration::from_secs(15))
            .text("ping"),
    )
}

/// One SSE frame: a named event with a JSON payload. A payload that cannot
/// be encoded degrades to an empty object rather than killing the stream --
/// the client treats an unreadable frame as noise, not as the turn's end.
fn event_frame(name: &str, data: serde_json::Value) -> Event {
    Event::default()
        .event(name)
        .json_data(&data)
        .unwrap_or_else(|_| Event::default().data("{}"))
}

/// The workspace turn itself, shared by [`create_message`] (one response at
/// the end) and [`create_message_stream`] (the same response, with the work
/// streamed while it happens). `progress` is `None` on the plain route: a
/// pipeline that behaved differently when observed would be a bug.
async fn run_workspace_turn(
    state: AppState,
    user: UserContext,
    id: Uuid,
    body: CreateMessageBody,
    progress: Option<futures::channel::mpsc::UnboundedSender<crate::pine_codegen::GenerationEvent>>,
) -> Result<(StatusCode, Json<WorkspaceTurnResponse>), ApiError> {
    let progress = progress.as_ref();
    if body.content.trim().is_empty() {
        return Err(ApiError::bad_request(
            "WORKSPACE_MESSAGE_REQUIRED",
            "message content must not be empty",
        ));
    }
    let database = database(&state)?;
    let workspace = db::get_indicator_workspace(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    crate::agent_routes::check_agent_limit(&state, &user)?;
    let user_message = db::create_indicator_workspace_message(
        database.pool(),
        user.user_id,
        id,
        "user",
        "message",
        body.content.trim(),
        // The image count, not the bytes: base64 payloads do not belong in a
        // transcript, but "this request had a screenshot" belongs in history.
        &serde_json::json!({
            "skill_id": body.skill_id,
            "image_count": body.images.len(),
            // The name, not the bytes: "this request carried a book" belongs
            // in history; a PDF does not.
            "document": body.document.as_ref().map(|d| &d.name),
        }),
    )
    .await?
    .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    let agent = state.agent.as_ref().ok_or_else(|| ApiError::unavailable("the agent is not configured: set AWS_BEDROCK_REGION, AWS_BEDROCK_MODEL_ID and AWS credentials"))?;
    // Screenshots: bounded and type-checked before anything expensive runs.
    // A rejected image is a 400 the shell can show, not a silent drop -- a
    // user who pasted a chart and got a text-only reading would not know why.
    if body.images.len() > MAX_MESSAGE_IMAGES {
        return Err(ApiError::bad_request(
            "TOO_MANY_IMAGES",
            &format!("a message may carry at most {MAX_MESSAGE_IMAGES} images"),
        ));
    }
    let mut screenshots = Vec::new();
    for image in &body.images {
        if !MESSAGE_IMAGE_TYPES.contains(&image.media_type.as_str()) {
            return Err(ApiError::bad_request(
                "UNSUPPORTED_IMAGE_TYPE",
                &format!(
                    "{} is not accepted; use one of {}",
                    image.media_type,
                    MESSAGE_IMAGE_TYPES.join(", ")
                ),
            ));
        }
        screenshots.push(ai_agent::chart_context::ChartScreenshot {
            media_type: image.media_type.clone(),
            data: image.data.clone(),
            label: Some("user-attached chart screenshot".to_string()),
        });
    }
    // The attached document is read at the boundary: extracted, bounded, and
    // a refusal the shell can show rather than a silent drop.
    let document_text = match &body.document {
        Some(attachment) => Some(
            crate::documents::prepare(&attachment.name, &attachment.data_base64)
                .map_err(|reason| ApiError::bad_request("DOCUMENT_UNREADABLE", &reason))?,
        ),
        None => None,
    };
    // The model's ask carries the attachments with it: the book's text
    // delimited ahead of the instruction, and a count of the screenshots that
    // ride as image blocks on the same message.
    let mut ask = String::new();
    if let Some(prepared) = &document_text {
        ask.push_str(&format!(
            "[The user attached a document: `{}`. Its extracted text follows, delimited -- \
             it describes the indicator to build.]\n--- BEGIN DOCUMENT {} ---\n{}\n--- END DOCUMENT ---\n\n",
            prepared.name, prepared.name, prepared.text
        ));
    }
    ask.push_str(body.content.trim());
    if !screenshots.is_empty() {
        ask.push_str(&format!(
            "\n\n[{} screenshot(s) of the indicator are attached to this message -- read its \
             plots, panels and lines off them. They are illustration, not data: never transcribe \
             values off them.]",
            screenshots.len()
        ));
    }
    // Standing preferences ride the request text (docs/30): the workspace
    // memory's preference list is instructions the user gave by doing --
    // tuning a layer's settings, removing a layer -- and the model must see
    // them where it reads the ask.
    let content = content_with_preferences(&ask, &workspace.memory);
    enforce_usage(
        &state,
        user.user_id,
        UsageMetric::AiCredit,
        CREDIT_WORKSPACE_TURN,
    )
    .await?;
    let system_prompt =
        crate::pine_codegen::script_system_prompt_compact(&workspace.symbol, &workspace.timeframe);
    let mut generated = crate::pine_codegen::generate_script(
        agent.llm().as_ref(),
        system_prompt.clone(),
        &content,
        // Iterative editing: a workspace with an active revision revises THAT
        // script instead of starting over -- "make the bands tighter" tightens
        // the bands and does not lose the user's other plots. Only pine-lite
        // sources qualify: legacy YAML concept documents must not ride along
        // as "the current script" -- the model would mimic their shape.
        match workspace.active_revision_id {
            Some(active_id) => {
                db::get_indicator_revision(database.pool(), user.user_id, id, active_id)
                    .await?
                    .map(|active| active.source)
                    .filter(|source| source.trim_start().starts_with("//@pine_lite"))
            }
            None => None,
        }
        .as_deref(),
        agent.max_tokens(),
        agent.temperature(),
        progress,
        // The screenshots finally reach the model: they were validated and
        // then dropped on the floor before -- the "read the indicator off my
        // chart" button sent images nobody looked at.
        &screenshots,
    )
    .await
    .map_err(ApiError::from)?;

    // Preview: run the vetted script over the workspace's stored candles so
    // the response carries honest numbers, while the revision stores the
    // SOURCE -- the shell attaches scripts as definitions and re-runs them
    // on the chart's own data every frame (the document path's live
    // concepts, in code form). A failed preview cannot produce a revision.
    // The vet passed; the replay is the last wait before the answer (docs/36).
    if let Some(sink) = progress {
        let _ = sink.unbounded_send(crate::pine_codegen::GenerationEvent::Previewing);
    }
    let mut source = generated.source.clone();
    let mut attempts = generated.attempts;
    let mut repaired_errors = generated.repaired_errors.clone();
    let mut preview_result = crate::indicator_preview::replay_script_preview(
        &state,
        database,
        &workspace.symbol,
        &workspace.timeframe,
        &source,
    )
    .await;
    if let Err(reason) = preview_result.as_ref() {
        let Some(reason) = reason.strip_prefix("the script failed at run time: ") else {
            return Err(ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "INDICATOR_PREVIEW_UNAVAILABLE",
                format!("the generated script could not be previewed: {reason}"),
            ));
        };
        let reason = reason.to_string();
        repaired_errors.push(format!("runtime preview failed: {reason}"));
        let repair_request = format!(
            "{content}\n\nThe previous Pine-Lite script passed static validation but failed \
             during runtime preview on {} {}. Repair the current script while preserving \
             the requested features. Exact runtime error: {reason}",
            workspace.symbol, workspace.timeframe
        );
        generated = crate::pine_codegen::generate_script(
            agent.llm().as_ref(),
            system_prompt,
            &repair_request,
            Some(&source),
            agent.max_tokens(),
            agent.temperature(),
            progress,
            &screenshots,
        )
        .await
        .map_err(ApiError::from)?;
        attempts += generated.attempts;
        repaired_errors.extend(generated.repaired_errors.clone());
        source = generated.source.clone();
        if let Some(sink) = progress {
            let _ = sink.unbounded_send(crate::pine_codegen::GenerationEvent::Previewing);
        }
        preview_result = crate::indicator_preview::replay_script_preview(
            &state,
            database,
            &workspace.symbol,
            &workspace.timeframe,
            &source,
        )
        .await;
    }
    let (preview, preview_stats, preview_note) = preview_result
        .map_err(|reason| {
            ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "INDICATOR_PREVIEW_FAILED",
                format!(
                    "the generated script still failed preview after the runtime repair pass: {reason}"
                ),
            )
        })
        .map(|(output, stats, note)| (output, Some(stats), note))?;
    let header = generated.header.clone();
    let title = header.title.clone().unwrap_or_else(|| "script".to_string());
    let preview_json = serde_json::to_value(&preview)
        .map_err(|err| ApiError::internal(format!("could not store indicator preview: {err}")))?;
    // The declared inputs ride the validation record (docs/25 layer
    // settings): the source just vetted, so re-parsing it for the
    // declarations is microseconds, and every later revision fetch -- the
    // auto-attach, the picker -- then carries the settings form's shape with
    // it, no re-vet needed.
    let declared_inputs = pine_lite::vet(&source)
        .map(|(_, parsed)| crate::script_routes::collect_inputs(&parsed))
        .unwrap_or_default();
    let validation = serde_json::json!({"valid": true, "engine": "pine-lite-v1", "representation": "code", "attempts": attempts, "repaired_errors": repaired_errors, "overlay": header.overlay, "preview_note": preview_note, "inputs": declared_inputs});
    let revision = db::create_indicator_revision(
        database.pool(),
        user.user_id,
        id,
        workspace.active_revision_id,
        &source,
        &format!("Generated script {}", title),
        "Generated from workspace message",
        &validation,
        &preview_json,
        "validated",
    )
    .await?
    .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    // The memory rewrite preserves the preference list (docs/30): a fresh
    // document without it would forget everything the user ever tuned.
    let mut memory = serde_json::json!({"last_request": body.content.trim(), "representation": "pine-lite", "revision": revision.revision_number});
    if let Some(prefs) = workspace.memory.get("preferences") {
        memory["preferences"] = prefs.clone();
    }
    db::update_indicator_workspace_memory(database.pool(), user.user_id, id, &memory).await?;
    let plots = preview.zones.len();
    let markers = preview.markers.len();
    let stats_levels = preview_stats.as_ref().map(|s| s.levels).unwrap_or(0);
    let kind_note = if header.overlay {
        "it draws on the price pane"
    } else {
        "it has its own pane under the chart"
    };
    // Strategy execution (docs/24 S1): a strategy run's headline rides the
    // chat row the way the plots summary does. S3: a zero-fill strategy is
    // also WARNED here -- the note is exactly what the model's next repair
    // round must see to loosen the entry condition.
    let strategy_note = preview_stats
        .as_ref()
        .filter(|s| s.strategy)
        .map(|s| {
            let mut note = format!(
                " Simulated {} trade(s), net {:.2}, max drawdown {:.1}%.",
                s.trades,
                s.net_profit,
                s.max_drawdown * 100.0
            );
            if let Some(warning) = &s.simulation_note {
                note.push_str(&format!(" WARNING: {warning}"));
            }
            note
        })
        .unwrap_or_default();
    // S3: the zero-fill warning cloned out here -- `preview_stats` itself
    // moves into the payload below, and Copy is gone (simulation_note owns
    // a String).
    let simulation_note = preview_stats
        .as_ref()
        .and_then(|s| s.simulation_note.clone());
    // The model's own report is the message when it wrote one: what the
    // script detects, what it draws, the knobs, the gaps, and the suggested
    // adjustments. The old receipt is the fallback for a reply that skipped
    // the report field.
    let assistant_report = generated.report.clone().unwrap_or_else(|| {
        format!(
            "Generated and validated revision {} (pine-lite script, {} model attempt(s)). Attached to the chart: {} plot(s), {} marker(s), {} drawing object(s), including {} box(es) and {} label(s) in its preview window; {}{}. The source is stored as code -- open the Pine Editor tab to read or edit it.",
            revision.revision_number,
            attempts,
            plots,
            markers,
            preview_stats.as_ref().map_or(0, |s| s.drawing_objects),
            preview_stats.as_ref().map_or(0, |s| s.boxes),
            preview_stats.as_ref().map_or(0, |s| s.labels),
            kind_note,
            strategy_note,
        )
    });
    let replay_receipt = match preview_stats.as_ref() {
        Some(stats) => {
            let cap_note = if stats.objects_truncated {
                " The drawing-object limit was reached."
            } else {
                ""
            };
            format!(
                "Saved as active validated revision #{}. {}-day preview: {} bars, {} plot(s), {} level(s), {} marker(s), and {} drawing object(s), including {} box(es) and {} label(s).{}",
                revision.revision_number,
                stats.window_days,
                stats.bars,
                stats.plots,
                stats.levels,
                stats.shapes,
                stats.drawing_objects,
                stats.boxes,
                stats.labels,
                cap_note,
            )
        }
        None => format!(
            "Saved as active validated revision #{}. Preview statistics are unavailable.",
            revision.revision_number,
        ),
    };
    let assistant_text = format!("{assistant_report}\n\n{replay_receipt}");
    let assistant_payload = serde_json::json!({
        "revision_id": revision.id,
        "revision_number": revision.revision_number,
        "revision_status": revision.status,
        "representation": "pine-lite",
        "kind": "indicator",
        "source": source,
        "overlay": header.overlay,
        "plots": plots,
        "levels": stats_levels,
        "markers": markers,
        // The preview run's own counts, rendered by the shell as the stats
        // row under the message -- the same honesty the document replay buys.
        "preview_stats": preview_stats,
        // S3: the zero-fill warning, so the shell can flag the stats card
        // even when the text row is not re-read.
        "simulation_note": simulation_note,
        // docs/25: the settings form's shape, so attaching from the chat row
        // needs no second fetch.
        "inputs": declared_inputs,
    });
    let assistant_message = db::create_indicator_workspace_message(
        database.pool(),
        user.user_id,
        id,
        "assistant",
        "revision",
        &assistant_text,
        &assistant_payload,
    )
    .await?
    .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    Ok((
        StatusCode::CREATED,
        Json(WorkspaceTurnResponse {
            user_message: user_message.into(),
            assistant_message: assistant_message.into(),
            revision: revision.into(),
            strategy_id: String::new(),
        }),
    ))
}

/// `POST /indicator-workspaces/{id}/revisions/{revision_id}/restore`.
pub async fn restore_revision(
    State(state): State<AppState>,
    user: UserContext,
    Path((id, revision_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let restored =
        db::restore_indicator_revision(database(&state)?.pool(), user.user_id, id, revision_id)
            .await?;
    if !restored {
        return Err(ApiError::not_found(
            "validated indicator revision not found",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /indicator-workspaces/{id}/alerts`.
pub async fn set_alert(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
    ApiJson(body): ApiJson<SetAlertBody>,
) -> Result<StatusCode, ApiError> {
    if body.event_name.trim().is_empty() || !body.channels.is_array() {
        return Err(ApiError::bad_request(
            "INDICATOR_ALERT_INVALID",
            "event_name is required and channels must be an array",
        ));
    }
    if db::get_indicator_revision(database(&state)?.pool(), user.user_id, id, body.revision_id)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found("indicator revision not found"));
    }
    // Re-saving an existing preference is an update; only a new alert is
    // checked against the plan's alert cap.
    if !db::indicator_alert_preference_exists(
        database(&state)?.pool(),
        user.user_id,
        id,
        body.revision_id,
        body.event_name.trim(),
    )
    .await?
    {
        let saved =
            db::count_indicator_alert_preferences(database(&state)?.pool(), user.user_id).await?;
        crate::billing::enforce_capacity(
            &state,
            user.user_id,
            crate::billing::Resource::Alerts,
            saved,
        )
        .await?;
    }
    let saved = db::set_indicator_alert_preference(
        database(&state)?.pool(),
        user.user_id,
        id,
        body.revision_id,
        body.event_name.trim(),
        body.enabled,
        &body.channels,
    )
    .await?;
    if !saved {
        return Err(ApiError::not_found("indicator workspace not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Body of `POST /indicator-workspaces/{id}/preferences` (docs/30): one
/// observed preference, in prose ("The user set Length to 21 on \"HTF FVG\"").
#[derive(serde::Deserialize)]
pub struct PreferenceBody {
    /// The note to remember.
    pub note: String,
}

/// The preference list's cap (docs/30): enough history to learn from, small
/// enough to ride every generation prompt.
const MAX_PREFERENCES: usize = 20;

/// Merge one observed preference into a workspace memory document.
///
/// Preferences live under the `preferences` key as an array of prose notes,
/// newest last; an exact duplicate is a no-op (tuning the same knob back and
/// forth must not flood the list), and past the cap the oldest note falls
/// off. Every other memory key is preserved.
pub(crate) fn merge_preference(memory: &serde_json::Value, note: &str) -> serde_json::Value {
    let mut merged = memory.clone();
    let object = merged.as_object_mut();
    let Some(object) = object else {
        // A non-object memory is a legacy shape; start a clean document
        // rather than drop the note.
        return serde_json::json!({"preferences": [note]});
    };
    let mut prefs: Vec<serde_json::Value> = object
        .get("preferences")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default();
    if !prefs.iter().any(|p| p.as_str() == Some(note)) {
        prefs.push(serde_json::Value::String(note.to_string()));
        if prefs.len() > MAX_PREFERENCES {
            let overflow = prefs.len() - MAX_PREFERENCES;
            prefs.drain(0..overflow);
        }
    }
    object.insert("preferences".to_string(), serde_json::Value::Array(prefs));
    merged
}

/// The generation request with the workspace's standing preferences folded
/// in (docs/30). The preferences are INSTRUCTIONS the user gave by doing
/// (tuning a setting, removing a layer), so they ride the request text where
/// the model must see them -- a system-prompt mention would be advice about
/// a workspace the prompt cannot name.
pub(crate) fn content_with_preferences(content: &str, memory: &serde_json::Value) -> String {
    let prefs: Vec<&str> = memory
        .get("preferences")
        .and_then(|p| p.as_array())
        .map(|a| a.iter().filter_map(|p| p.as_str()).collect())
        .unwrap_or_default();
    if prefs.is_empty() {
        return content.to_string();
    }
    format!(
        "{content}\n\nStanding preferences on this workspace (the user set these by doing; honor them unless this request contradicts them):\n- {}",
        prefs.join("\n- ")
    )
}

/// `POST /indicator-workspaces/{id}/preferences` -- record one observed
/// preference (docs/30). Fire-and-forget from the shell; a duplicate is a
/// no-op, and the list caps at [`MAX_PREFERENCES`].
pub async fn record_preference(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
    ApiJson(body): ApiJson<PreferenceBody>,
) -> Result<StatusCode, ApiError> {
    let note = body.note.trim();
    if note.is_empty() || note.len() > 200 {
        return Err(ApiError::bad_request(
            "PREFERENCE_INVALID",
            "a preference note is 1-200 characters of prose",
        ));
    }
    let workspace = db::get_indicator_workspace(database(&state)?.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    let memory = merge_preference(&workspace.memory, note);
    db::update_indicator_workspace_memory(database(&state)?.pool(), user.user_id, id, &memory)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /indicator-workspaces/{id}`.
pub async fn get(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
) -> Result<Json<WorkspaceResponse>, ApiError> {
    let row = db::get_indicator_workspace(database(&state)?.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    Ok(Json(row.into()))
}

/// `DELETE /indicator-workspaces/{id}`.
pub async fn delete(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let deleted =
        db::delete_indicator_workspace(database(&state)?.pool(), user.user_id, id).await?;
    if !deleted {
        return Err(ApiError::not_found("indicator workspace not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /indicator-workspaces/{id}/revisions/{revision_id}`.
///
/// Dedicated single-revision source/preview read, rather than having the
/// client paginate the revisions list to find one.
pub async fn get_revision(
    State(state): State<AppState>,
    user: UserContext,
    Path((id, revision_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<RevisionResponse>, ApiError> {
    let row = db::get_indicator_revision(database(&state)?.pool(), user.user_id, id, revision_id)
        .await?
        .ok_or_else(|| ApiError::not_found("indicator revision not found"))?;
    Ok(Json(row.into()))
}

/// Body of the screenshot self-review endpoint.
#[derive(Debug, Deserialize)]
pub struct ReviewBody {
    /// Screenshots of the chart the revision is attached to. At least one:
    /// a review without a picture would be a re-read of the source, which
    /// the generator already did.
    pub images: Vec<MessageImage>,
}

/// Response of the screenshot self-review endpoint.
#[derive(Debug, Serialize)]
pub struct ReviewResponse {
    /// The reviewer's prose: what renders, what is wrong, what to change.
    pub review: String,
}

/// `POST /indicator-workspaces/{id}/revisions/{revision_id}/review`.
///
/// The model looks at a screenshot of the chart the revision is attached to
/// and reports bugs and missing pieces against the document it generated --
/// closing the loop the generation path leaves open.
pub async fn review_revision(
    State(state): State<AppState>,
    user: UserContext,
    Path((id, revision_id)): Path<(Uuid, Uuid)>,
    ApiJson(body): ApiJson<ReviewBody>,
) -> Result<Json<ReviewResponse>, ApiError> {
    if body.images.is_empty() {
        return Err(ApiError::bad_request(
            "REVIEW_IMAGE_REQUIRED",
            "a review needs at least one screenshot of the chart",
        ));
    }
    if body.images.len() > MAX_MESSAGE_IMAGES {
        return Err(ApiError::bad_request(
            "TOO_MANY_IMAGES",
            &format!("a review may carry at most {MAX_MESSAGE_IMAGES} images"),
        ));
    }
    for image in &body.images {
        if !MESSAGE_IMAGE_TYPES.contains(&image.media_type.as_str()) {
            return Err(ApiError::bad_request(
                "UNSUPPORTED_IMAGE_TYPE",
                &format!(
                    "{} is not accepted; use one of {}",
                    image.media_type,
                    MESSAGE_IMAGE_TYPES.join(", ")
                ),
            ));
        }
    }
    let database = database(&state)?;
    let row = db::get_indicator_revision(database.pool(), user.user_id, id, revision_id)
        .await?
        .ok_or_else(|| ApiError::not_found("indicator revision not found"))?;
    // The original ask lives in the workspace's memory -- the same compact
    // record `create_message` writes -- so the review can measure the render
    // against the request, not only against the source.
    let original_request = db::get_indicator_workspace(database.pool(), user.user_id, id)
        .await?
        .and_then(|workspace| {
            workspace
                .memory
                .get("last_request")
                .and_then(|value| value.as_str().map(str::to_string))
        });
    let preview_note = row
        .validation
        .get("preview_note")
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    let agent = state.agent.as_ref().ok_or_else(|| {
        ApiError::unavailable("the agent is not configured: set AWS_BEDROCK_REGION, AWS_BEDROCK_MODEL_ID and AWS credentials")
    })?;
    enforce_usage(&state, user.user_id, UsageMetric::AiCredit, CREDIT_REVIEW).await?;
    let request = ai_agent::ReviewRequest {
        document_source: row.source,
        original_request,
        preview_note,
        images: body
            .images
            .into_iter()
            .map(|image| ai_agent::chart_context::ChartScreenshot {
                media_type: image.media_type,
                data: image.data,
                label: Some("chart screenshot with the revision attached".into()),
            })
            .collect(),
    };
    let review = agent
        .review_document(&request)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(ReviewResponse { review }))
}

/// `GET /indicator-workspaces/{id}/alerts`.
pub async fn list_alerts(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<AlertPreferenceResponse>>, ApiError> {
    let database = database(&state)?;
    if db::get_indicator_workspace(database.pool(), user.user_id, id)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found("indicator workspace not found"));
    }
    let rows =
        db::list_indicator_alert_preferences(database.pool(), user.user_id, id, DEFAULT_LIMIT)
            .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// `GET /indicator-workspaces/{id}/bot-drafts`.
pub async fn list_bot_drafts(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<BotDraftResponse>>, ApiError> {
    let database = database(&state)?;
    if db::get_indicator_workspace(database.pool(), user.user_id, id)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found("indicator workspace not found"));
    }
    let rows =
        db::list_indicator_bot_drafts(database.pool(), user.user_id, id, DEFAULT_LIMIT).await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// `POST /indicator-workspaces/{id}/bot-drafts`.
pub async fn create_bot_draft(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
    ApiJson(body): ApiJson<CreateBotDraftBody>,
) -> Result<(StatusCode, Json<BotDraftResponse>), ApiError> {
    if !matches!(body.mode.as_str(), "paper" | "live") {
        return Err(ApiError::bad_request(
            "INDICATOR_BOT_MODE_INVALID",
            "mode must be paper or live",
        ));
    }
    let draft = db::create_indicator_bot_draft(
        database(&state)?.pool(),
        user.user_id,
        id,
        body.revision_id,
        body.strategy_id,
        body.backtest_id,
        &body.mode,
        body.venue.as_deref(),
        &body.risk,
    )
    .await?
    .ok_or_else(|| ApiError::not_found("workspace revision or strategy not found"))?;
    Ok((StatusCode::CREATED, Json(draft.into())))
}

/// Body of the promote endpoint.
#[derive(Debug, Deserialize)]
pub struct PromoteBody {
    /// The revision whose concepts become a tradeable strategy.
    pub revision_id: Uuid,
    /// What the entry should be, in the user's own words. The detector's
    /// concepts are the *measurements*; this says what acting on them means --
    /// "enter on a fresh gap and stop below the band". Optional: absent, the
    /// agent writes the conventional entry for the concepts it finds.
    #[serde(default)]
    pub entry_instruction: Option<String>,
}

/// `POST /indicator-workspaces/{id}/promote`.
///
/// Turns a generated **indicator** revision into a tradeable **strategy**:
/// the revision's concepts are carried over verbatim as the strategy's own
/// measurements, and the agent writes entry/risk/invalidation around them.
/// The result is validated, sandbox-checked, and stored as a strategy the
/// normal bot-draft path can pin -- the funnel from detection to paper trading
/// without re-describing the indicator.
///
/// # Errors
/// 404 when the workspace or revision is not the caller's; 503 without an
/// agent; 422 when the promoted document is refused by the sandbox.
pub async fn promote_revision(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
    ApiJson(body): ApiJson<PromoteBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let database = database(&state)?;
    let workspace = db::get_indicator_workspace(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    let revision = db::get_indicator_revision(database.pool(), user.user_id, id, body.revision_id)
        .await?
        .ok_or_else(|| ApiError::not_found("indicator revision not found"))?;
    let agent = state
        .agent
        .as_ref()
        .ok_or_else(|| ApiError::unavailable("the agent is not configured"))?;

    // The capability view (docs/39): tool results carry their provenance.
    let (provider, symbol_class) = venue_routes::market_scope();
    let capabilities =
        ai_agent::CapabilityView::new(state.capability_registry.clone(), provider, symbol_class);

    // The revision's concepts come from the stored preview, which is where
    // the generator put them; a revision whose preview predates concepts is
    // promoted as a strategy the agent writes from its summary alone.
    let concepts: Vec<serde_json::Value> = revision
        .preview
        .get("concepts")
        .and_then(|c| c.as_array().cloned())
        .unwrap_or_default();
    let concepts_yaml = concepts
        .iter()
        .map(|c| serde_json::to_string(c).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    let registry_states = revision
        .preview
        .get("registry_concepts")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let registry_yaml = registry_states
        .iter()
        .enumerate()
        .map(|(index, state)| {
            let alias = state
                .get("alias")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("concept");
            let name = strategy_concept_name(alias, index);
            let mut declaration = state.clone();
            if let Some(object) = declaration.as_object_mut() {
                object.insert("name".into(), serde_json::Value::String(name));
                object.insert("alias".into(), serde_json::Value::String(alias.to_string()));
            }
            serde_json::to_string(&declaration).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let instruction = body.entry_instruction.as_deref().unwrap_or(
        "Choose the conventional entry: act when a fresh band appears and confirm \
         with reclaim or rejection; stop on the far side of the band; take profit \
         at two times the risk.",
    );
    let description = format!(
        "Promote this generated indicator into a `kind: strategy` document. Carry \
         every inline definition below into `concepts:` unchanged. Carry every \
         registry declaration below into `registry_concepts:` unchanged, including \
         its canonical id, version, alias, description, and parameters. Refer to \
         registry declarations by their local `name` in conditions using \
         concepts.<name>.fresh/.exists/.value/.top/.bottom/.mitigated. Registry \
         `.value` reads the latest numeric indicator series value. Write entry, \
         risk and invalidation rules. Entry instruction: {instruction}. Workspace: \
         {}. Symbol: {}. timeframes.entry MUST be exactly `{}`. Inline concepts, \
         JSON form one per line: {concepts_yaml}. Registry declarations, JSON \
         form one per line: {registry_yaml}",
        workspace.name, workspace.symbol, workspace.timeframe
    );

    let mut request =
        ai_agent::StrategyRequest::new(description, &workspace.symbol, &workspace.timeframe);
    request.max_attempts = Some(5);
    request = request.with_capabilities(capabilities);

    enforce_usage(
        &state,
        user.user_id,
        UsageMetric::AiCredit,
        CREDIT_STRATEGY_GENERATION,
    )
    .await?;
    let generated = agent
        .generate_strategy(&request)
        .await
        .map_err(ApiError::from)?;
    let attempts = generated.attempts;
    let document = generated.document().clone();
    crate::strategy_routes::validate_registry_concepts(&document)?;
    for (index, expected) in registry_states.iter().enumerate() {
        let alias = expected
            .get("alias")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("concept");
        let expected_name = strategy_concept_name(alias, index);
        let preserved = document
            .registry_concepts
            .iter()
            .find(|candidate| candidate.name == expected_name)
            .is_some_and(|candidate| {
                candidate.state_id.as_deref()
                    == expected.get("state_id").and_then(serde_json::Value::as_str)
                    && Some(candidate.concept_id.as_str())
                        == expected
                            .get("concept_id")
                            .and_then(serde_json::Value::as_str)
                    && Some(candidate.concept_version.as_str())
                        == expected
                            .get("concept_version")
                            .and_then(serde_json::Value::as_str)
                    && Some(candidate.alias.as_str())
                        == expected.get("alias").and_then(serde_json::Value::as_str)
                    && Some(candidate.description.as_str())
                        == expected
                            .get("description")
                            .and_then(serde_json::Value::as_str)
                    && serde_json::to_value(&candidate.parameters).ok().as_ref()
                        == expected.get("parameters")
            });
        if !preserved {
            return Err(ApiError::bad_request(
                "PROMOTION_CONCEPT_STATE_CHANGED",
                format!(
                    "strategy generation did not preserve registry concept state {} ({}) exactly",
                    index + 1,
                    alias
                ),
            ));
        }
    }
    let yaml = generated.yaml.clone();
    let validated = generated.into_validated();
    // A promoted document WILL be traded, unlike a preview: the sandbox check
    // is mandatory here, not skipped for indicator kinds.
    Decisions::sandboxed(state.sandbox.as_ref(), &validated).map_err(|err| {
        ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "INDICATOR_SANDBOX_REFUSED",
            err.to_string(),
        )
    })?;

    let strategy = serde_json::to_value(&document)
        .map_err(|err| ApiError::internal(format!("could not store promoted strategy: {err}")))?;
    let strategy_id = db::create_strategy(
        database.pool(),
        user.user_id,
        &document.name,
        &document.version,
        &strategy,
        "ai_agent",
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "strategy_id": strategy_id,
            "revision_id": body.revision_id,
            "kind": document.kind.to_string(),
            "source": yaml,
            "attempts": attempts,
        })),
    ))
}

fn strategy_concept_name(alias: &str, index: usize) -> String {
    let mut name = String::new();
    let mut underscore = false;
    for character in alias.chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            name.push(character);
            underscore = false;
        } else if !underscore && !name.is_empty() {
            name.push('_');
            underscore = true;
        }
    }
    while name.ends_with('_') {
        name.pop();
    }
    if name.is_empty() {
        name.push_str("concept");
    }
    if name.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        name.insert_str(0, "concept_");
    }
    name.push_str(&format!("_{index}"));
    name
}

/// Body of the draft approval endpoint.
#[derive(Debug, Deserialize)]
pub struct ApproveDraftBody {
    /// Optional backtest that validates the strategy's historical performance.
    pub backtest_id: Option<Uuid>,
}

/// `POST /indicator-workspaces/{id}/bot-drafts/{draft_id}/approve`.
///
/// Approves a draft, optionally linking a backtest, then creates a bot from
/// the pinned strategy. The draft transitions through `approved` → `promoted`.
/// The bot is started through the same risk-gated path as `POST /bots`.
pub async fn approve_bot_draft(
    State(state): State<AppState>,
    user: UserContext,
    Path((id, draft_id)): Path<(Uuid, Uuid)>,
    ApiJson(body): ApiJson<ApproveDraftBody>,
) -> Result<(StatusCode, Json<BotDraftResponse>), ApiError> {
    let database = database(&state)?;
    let draft = db::approve_indicator_bot_draft(
        database.pool(),
        user.user_id,
        id,
        draft_id,
        body.backtest_id,
    )
    .await?
    .ok_or_else(|| {
        ApiError::bad_request(
            "INDICATOR_DRAFT_NOT_APPROVABLE",
            "draft not found, not owned, not in draft status, or backtest constraint failed",
        )
    })?;

    // Discipline Guard: hard block when the user's daily limits are breached.
    crate::discipline_guard::assert_allowed(&state, user.user_id, "approve bot draft").await?;

    // Build the bot through the same risk-gated path as POST /bots.
    let strategy = db::strategies::get_strategy(database.pool(), user.user_id, draft.strategy_id)
        .await
        .map_err(|e| ApiError::internal(format!("could not read strategy: {e}")))?
        .ok_or_else(|| ApiError::internal("strategy referenced by draft does not exist"))?;

    let source = serde_json::to_string(&strategy.document)
        .map_err(|e| ApiError::internal(format!("the stored document is not readable: {e}")))?;
    let validated = strategy_dsl::parse_and_validate(&source).map_err(ApiError::from)?;
    let document = validated.document().clone();

    // Validate the strategy can run (direction, risk block, etc.)
    strategy_runtime::StrategyEngine::new(&validated, strategy_runtime::RuntimeConfig::default())
        .map_err(|e| {
        ApiError::coded(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "STRATEGY_NOT_RUNNABLE",
            e.to_string(),
        )
    })?;

    let mode = draft.mode.as_str();
    let limits = trading_engine::RiskLimits {
        max_risk_pct: draft
            .risk
            .get("max_risk_pct")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0),
        ..trading_engine::RiskLimits::default()
    };
    let rolling = strategy_runtime::RollingConfig::new(
        strategy_runtime::RuntimeConfig::default().max_history,
        500,
        Default::default(),
    );

    // Sandboxed: principle #6 applies to indicator-generated bots too.
    let strategy_exec = trading_engine::Decisions::sandboxed(state.sandbox.as_ref(), &validated)
        .map_err(|e| {
            ApiError::coded(
                axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                "STRATEGY_NOT_RUNNABLE",
                e.to_string(),
            )
        })?;

    let bot_config = trading_engine::PaperConfig {
        symbol: document.market.clone(),
        limits,
        fills: strategy_runtime::SimulatorConfig::default(),
        rolling,
    };
    let bot = trading_engine::PaperBot::with_strategy(strategy_exec, &validated, bot_config);
    if let Some(note) = bot.clamp_note() {
        tracing::warn!(%note, "the requested risk was clamped");
    }

    // Create the bot row first, then start the task.
    let (bot_id, _created) = db::bots::create_bot_with_key(
        database.pool(),
        user.user_id,
        draft.strategy_id,
        mode,
        draft.venue.as_deref(),
        None,
    )
    .await?;

    // Link the bot back to the draft.
    db::set_indicator_bot_draft_bot_id(database.pool(), user.user_id, draft_id, bot_id).await?;

    state
        .bots
        .start(bot_id, user.user_id, (**database).clone(), bot);

    // Re-read the draft to return the updated row with bot_id.
    let updated_draft = db::get_indicator_bot_draft(database.pool(), user.user_id, id, draft_id)
        .await
        .map_err(|e| ApiError::internal(format!("could not read updated draft: {e}")))?;

    Ok((
        StatusCode::CREATED,
        Json(
            updated_draft
                .map(BotDraftResponse::from)
                .unwrap_or(draft.into()),
        ),
    ))
}

/// Body of `POST /indicator-workspaces/{id}/scripts` -- the hand-written
/// path: the author (or their outside AI) pastes pine-lite source; the
/// platform vets it exactly as it vets the generator's output. No model in
/// the loop.
#[derive(Debug, Deserialize)]
pub struct SubmitScriptBody {
    /// The full source, `//@pine_lite` header included.
    pub source: String,
    /// Where it came from, for the revision history ("pasted", "edited", ...).
    #[serde(default)]
    pub origin: Option<String>,
}

/// `POST /indicator-workspaces/{id}/scripts`.
///
/// The Pine-editor flow: paste code, get the same line/col refusals the
/// generator's repair loop sees, and -- when it vets -- a revision stored as
/// code, previewed over the workspace's own candles, and attached. A failing
/// script is a 422 with the full issue list, so an editor can show every
/// error at once and the author can fix and resubmit.
pub async fn submit_script(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<Uuid>,
    ApiJson(body): ApiJson<SubmitScriptBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let database = database(&state)?;
    let workspace = db::get_indicator_workspace(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    // Vet first: identical treatment to the generator's output, which is the
    // point -- the platform does not care who wrote the code. The 422's
    // issues array carries every refusal with line and column, so an editor
    // can show them all at once.
    let (header, parsed) = pine_lite::vet(&body.source).map_err(|errs| {
        ApiError::from(strategy_dsl::DslError::Validation {
            issues: errs
                .iter()
                .map(|e| {
                    strategy_dsl::ValidationIssue::new(
                        "script",
                        format!(
                            "line {} col {} [{}]: {}",
                            e.span.line,
                            e.span.col,
                            pine_lite::kind_name(e.kind),
                            e.message
                        ),
                    )
                })
                .collect(),
        })
    })?;
    let title = header.title.clone().unwrap_or_else(|| "script".to_string());
    let revision_tag = format!("script:{title}");
    let (preview, preview_stats, preview_note) =
        match crate::indicator_preview::replay_script_preview(
            &state,
            database,
            &workspace.symbol,
            &workspace.timeframe,
            &body.source,
        )
        .await
        {
            Ok((output, stats, run_note)) => (output, Some(stats), run_note),
            Err(reason) => (
                chart_engine::IndicatorOutput {
                    revision_id: revision_tag.clone(),
                    name: Some(title.clone()),
                    concepts: Vec::new(),
                    registry_concepts: Vec::new(),
                    evidence: Vec::new(),
                    zones: Vec::new(),
                    markers: Vec::new(),
                    links: Vec::new(),
                    trendlines: Vec::new(),
                },
                None,
                serde_json::Value::String(reason),
            ),
        };
    let preview_json = serde_json::to_value(&preview)
        .map_err(|err| ApiError::internal(format!("could not store indicator preview: {err}")))?;
    // The declared inputs ride the validation record (docs/25 layer
    // settings): any later fetch of this revision -- the auto-attach, the
    // picker -- carries the settings form's shape with it, so the shell never
    // re-vets a stored revision just to learn its knobs.
    let declared_inputs = crate::script_routes::collect_inputs(&parsed);
    let validation = serde_json::json!({
        "valid": true,
        "engine": "pine-lite-v1",
        "representation": "code",
        "attempts": 1,
        "repaired_errors": [],
        "overlay": header.overlay,
        "origin": body.origin.as_deref().unwrap_or("pasted"),
        "preview_note": preview_note,
        "inputs": declared_inputs,
    });
    let origin = body.origin.unwrap_or_else(|| "Pasted script".to_string());
    let revision = db::create_indicator_revision(
        database.pool(),
        user.user_id,
        id,
        workspace.active_revision_id,
        &body.source,
        &format!("{origin}: {title}"),
        "Submitted by hand through the script editor",
        &validation,
        &preview_json,
        "validated",
    )
    .await?
    .ok_or_else(|| ApiError::not_found("indicator workspace not found"))?;
    let mut memory =
        serde_json::json!({"representation": "pine-lite", "revision": revision.revision_number});
    // Same preservation as the generation path (docs/30).
    if let Some(prefs) = workspace.memory.get("preferences") {
        memory["preferences"] = prefs.clone();
    }
    db::update_indicator_workspace_memory(database.pool(), user.user_id, id, &memory).await?;
    let plots = preview.zones.len();
    let markers = preview.markers.len();
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "revision_id": revision.id,
            "revision_number": revision.revision_number,
            "source": body.source,
            "overlay": header.overlay,
            "title": title,
            "plots": plots,
            "markers": markers,
            "preview_stats": preview_stats,
            "inputs": declared_inputs,
        })),
    ))
}

#[cfg(test)]
mod tests {
    //! docs/30: preference learning's two pure pieces -- the merge into the
    //! workspace memory and the injection into the generation request.

    use super::{content_with_preferences, merge_preference, MAX_PREFERENCES};

    #[test]
    fn a_preference_merges_dedups_and_caps() {
        let mut memory = serde_json::json!({"last_request": "an fvg indicator"});
        memory = merge_preference(&memory, "The user set Length to 21 on \"RSI\"");
        memory = merge_preference(&memory, "The user removed the \"HTF FVG\" layer");
        // The merge preserves the memory's other keys.
        assert_eq!(memory["last_request"], "an fvg indicator");
        let prefs = memory["preferences"].as_array().expect("the list");
        assert_eq!(prefs.len(), 2);
        // An exact duplicate is a no-op -- tuning back and forth must not flood.
        memory = merge_preference(&memory, "The user set Length to 21 on \"RSI\"");
        assert_eq!(
            memory["preferences"].as_array().unwrap().len(),
            2,
            "deduped"
        );
        // Past the cap the oldest note falls off.
        for i in 0..MAX_PREFERENCES + 5 {
            memory = merge_preference(&memory, &format!("note {i}"));
        }
        let prefs = memory["preferences"].as_array().unwrap();
        assert_eq!(prefs.len(), MAX_PREFERENCES, "capped");
        assert_eq!(
            prefs.last().unwrap(),
            &serde_json::json!(format!("note {}", MAX_PREFERENCES + 4))
        );
    }

    #[test]
    fn a_non_object_memory_still_records() {
        let memory = merge_preference(&serde_json::json!("legacy"), "note");
        assert_eq!(memory["preferences"][0], "note");
    }

    #[test]
    fn preferences_ride_the_generation_request() {
        let memory = serde_json::json!({"preferences": ["The user set Length to 21 on \"RSI\""]});
        let content = content_with_preferences("make it faster", &memory);
        assert!(content.starts_with("make it faster"), "the ask comes first");
        assert!(
            content.contains("Standing preferences"),
            "the block is labeled"
        );
        assert!(content.contains("Length to 21"), "the note rides along");
        // No preferences: the content is untouched, not decorated.
        let plain = content_with_preferences("make it faster", &serde_json::json!({}));
        assert_eq!(plain, "make it faster");
    }
}
