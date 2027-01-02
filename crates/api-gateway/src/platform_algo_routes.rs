//! Platform-owned algo bot analysis, paper execution and operator endpoints.
//!
//! Isolated from user bots: all persistence goes to `platform_algo_*` tables.
//!
//! ## Operator auth is fail-closed
//!
//! Every `/platform/algo/*` route requires [`PlatformAdmin`]. Operators are
//! configured in one of two ways:
//!
//! * `PLATFORM_ALGO_ADMIN_TOKEN` -- a static bearer token for scripts/ops;
//! * `PLATFORM_ALGO_ADMIN_EMAILS` -- a comma-separated allowlist of account
//!   emails whose normal session JWT grants platform admin.
//!
//! With neither configured, every route answers 503 rather than falling open.
//! Platform capital and kill switches are not user-owned data, so the default
//! is deny.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex as StdMutex};

use analytics_core::types::{Candle, Timeframe};
use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use subtle::ConstantTimeEq;

use crate::auth::now_seconds;
use crate::error::ApiError;
use crate::extract::ApiQuery;
use crate::AppState;
use platform_algo::{
    analyze_symbol_with_research_and_slaves, execute_paper_decision, manage_hedge_leg,
    replay_stored_decision, utc_day_start_ns, BotStatus, ExecutionOutcome, OpenPosition,
    PaperExecutionConfig, PlatformBotConfig, Portfolio, PositionLeg, PositionSide, PriceBar,
    TradeDecision, DEFAULT_PAPER_CAPITAL,
};
use platform_algo::metrics::{
    record_execution, record_execution_failure, record_portfolio, record_run, record_run_error,
    record_run_timestamp, reason_code,
};

/// The platform owner always keeps operator access, so the performance
/// dashboard works for the owner account even when `PLATFORM_ALGO_ADMIN_EMAILS`
/// is not set. Additional operators can be added through the environment.
pub const DEFAULT_PLATFORM_OWNER_EMAIL: &str = "haithammisape@gmail.com";

/// Operator credentials for `/platform/algo/*` (fail-closed).
#[derive(Clone, Default)]
pub struct PlatformAdminConfig {
    token: Option<String>,
    emails: HashSet<String>,
}

impl std::fmt::Debug for PlatformAdminConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlatformAdminConfig")
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("emails", &self.emails.len())
            .finish()
    }
}

impl PlatformAdminConfig {
    /// Build from an operator token and/or an email allowlist (for tests and
    /// explicit wiring).
    #[must_use]
    pub fn new(
        token: Option<String>,
        emails: impl IntoIterator<Item = String>,
    ) -> Self {
        let token = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let emails = emails
            .into_iter()
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        Self { token, emails }
    }

    /// Read operator credentials from the environment. The platform owner
    /// account ([`DEFAULT_PLATFORM_OWNER_EMAIL`]) is always included; any
    /// `PLATFORM_ALGO_ADMIN_TOKEN` and `PLATFORM_ALGO_ADMIN_EMAILS` entries
    /// extend that allowlist. Explicit construction through [`Self::new`] is
    /// unaffected (tests can still build an unconfigured runtime).
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let token = std::env::var("PLATFORM_ALGO_ADMIN_TOKEN").ok();
        let mut emails = std::env::var("PLATFORM_ALGO_ADMIN_EMAILS")
            .unwrap_or_default()
            .split(',')
            .map(str::to_string)
            .collect::<Vec<_>>();
        emails.push(DEFAULT_PLATFORM_OWNER_EMAIL.to_string());
        let config = Self::new(token, emails);
        config.is_configured().then_some(config)
    }

    /// Whether any credential source is configured.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.token.is_some() || !self.emails.is_empty()
    }

    /// Constant-time check of the static operator token.
    #[must_use]
    pub fn allows_token(&self, token: &str) -> bool {
        let Some(expected) = self.token.as_deref() else {
            return false;
        };
        if expected.len() != token.len() {
            return false;
        }
        expected.as_bytes().ct_eq(token.as_bytes()).unwrap_u8() == 1
    }

    /// Case-insensitive allowlist check for an authenticated account email.
    #[must_use]
    pub fn allows_email(&self, email: &str) -> bool {
        self.emails.contains(&email.trim().to_ascii_lowercase())
    }
}

/// Process-local runtime for the platform algo bot: operator auth config plus
/// the single-flight run lock shared by the scheduler and `run-once`.
pub struct PlatformAlgoRuntime {
    admin: Option<PlatformAdminConfig>,
    run_lock: tokio::sync::Mutex<()>,
}

impl PlatformAlgoRuntime {
    /// Build from an explicit admin configuration.
    #[must_use]
    pub fn new(admin: Option<PlatformAdminConfig>) -> Self {
        Self {
            admin,
            run_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Build from `PLATFORM_ALGO_ADMIN_TOKEN` / `PLATFORM_ALGO_ADMIN_EMAILS`.
    #[must_use]
    pub fn from_env() -> Self {
        Self::new(PlatformAdminConfig::from_env())
    }

    /// The configured operator credentials, if any.
    #[must_use]
    pub fn admin(&self) -> Option<&PlatformAdminConfig> {
        self.admin.as_ref()
    }

    /// Try to start a single-flight platform run. Returns 409 when another run
    /// is already in progress.
    ///
    /// # Errors
    /// Returns [`ApiError`] `409 RUN_IN_PROGRESS` when the lock is held.
    pub fn try_begin_run(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, ApiError> {
        self.run_lock.try_lock().map_err(|_| {
            ApiError::coded(
                StatusCode::CONFLICT,
                "RUN_IN_PROGRESS",
                "a platform algo run is already in progress",
            )
        })
    }

    /// Whether a platform run currently holds the single-flight lock.
    #[must_use]
    pub fn run_active(&self) -> bool {
        match self.run_lock.try_lock() {
            Ok(_) => false,
            Err(_) => true,
        }
    }
}

/// Extractor requiring platform-operator credentials.
///
/// Accepts either the static operator token or a valid session JWT whose email
/// is in the admin allowlist. Missing bearer => 401, authenticated but not an
/// operator => 403, no operator credentials configured => 503 (fail closed).
#[derive(Debug, Clone, Copy)]
pub struct PlatformAdmin;

impl FromRequestParts<AppState> for PlatformAdmin {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(admin) = state.platform_algo.admin() else {
            return Err(ApiError::coded(
                StatusCode::SERVICE_UNAVAILABLE,
                "PLATFORM_ADMIN_NOT_CONFIGURED",
                "platform operator access is not configured (set PLATFORM_ALGO_ADMIN_TOKEN \
                 or PLATFORM_ALGO_ADMIN_EMAILS)",
            ));
        };
        if !admin.is_configured() {
            return Err(ApiError::coded(
                StatusCode::SERVICE_UNAVAILABLE,
                "PLATFORM_ADMIN_NOT_CONFIGURED",
                "platform operator access is not configured",
            ));
        }
        let token = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                ApiError::unauthorized("an `Authorization: Bearer <token>` header is required")
            })?;

        if admin.allows_token(token) {
            return Ok(Self);
        }
        if let Some(auth) = state.auth.as_ref() {
            if let Ok(claims) = auth.verify(token, now_seconds()) {
                if admin.allows_email(&claims.email) {
                    return Ok(Self);
                }
                return Err(ApiError::coded(
                    StatusCode::FORBIDDEN,
                    "FORBIDDEN",
                    "this account is not a platform operator",
                ));
            }
        }
        Err(ApiError::unauthorized(
            "platform operator credentials are missing, malformed or expired",
        ))
    }
}

fn decision_db_str(decision: TradeDecision) -> &'static str {
    match decision {
        TradeDecision::Buy => "BUY",
        TradeDecision::Sell => "SELL",
        TradeDecision::Wait => "WAIT",
        TradeDecision::NoTrade => "NO_TRADE",
    }
}

/// Deliver a concise platform-bot activity digest to each configured Telegram
/// chat. `TELEGRAM_CHAT_ID` accepts comma-separated private or group chat IDs.
/// Missing configuration and Telegram outages never affect a trading run.
pub(crate) fn notify_platform_algo_telegram(text: String) {
    let token = std::env::var("TELEGRAM_BOT_TOKEN").ok();
    let chat_ids = std::env::var("TELEGRAM_CHAT_ID")
        .ok()
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|chat_id| !chat_id.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let Some(token) = token.filter(|value| !value.trim().is_empty()) else { return; };
    if chat_ids.is_empty() { return; }
    let base = std::env::var("TELEGRAM_API_BASE")
        .unwrap_or_else(|_| "https://api.telegram.org".to_string())
        .trim_end_matches('/')
        .to_string();
    let text: String = text.chars().take(3800).collect();
    tokio::spawn(async move {
        let client = reqwest::Client::new();
        for chat_id in chat_ids {
            let result = client
                .post(format!("{base}/bot{token}/sendMessage"))
                .json(&serde_json::json!({"chat_id": chat_id, "text": text.clone(), "disable_web_page_preview": true}))
                .timeout(std::time::Duration::from_secs(5))
                .send()
                .await;
            match result {
                Ok(response) if response.status().is_success() => {}
                Ok(response) => tracing::warn!(status = %response.status(), "platform algo Telegram notification was rejected"),
                Err(_) => tracing::warn!("platform algo Telegram notification failed"),
            }
        }
    });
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
    let normalized = s.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "1m" | "m1" => Some(Timeframe::M1),
        "3m" | "m3" => Some(Timeframe::M3),
        "5m" | "m5" => Some(Timeframe::M5),
        "15m" | "m15" => Some(Timeframe::M15),
        "30m" | "m30" => Some(Timeframe::M30),
        "1h" | "h1" => Some(Timeframe::H1),
        "2h" | "h2" => Some(Timeframe::H2),
        "4h" | "h4" => Some(Timeframe::H4),
        "6h" | "h6" => Some(Timeframe::H6),
        "8h" | "h8" => Some(Timeframe::H8),
        "12h" | "h12" => Some(Timeframe::H12),
        "1d" | "1day" | "d1" => Some(Timeframe::D1),
        "3d" | "d3" => Some(Timeframe::D3),
        "1w" | "w1" => Some(Timeframe::W1),
        _ => None,
    }
}

/// Canonical, parseable ladder label for a timeframe.
pub(crate) fn timeframe_label(tf: Timeframe) -> &'static str {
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

pub(crate) fn symbols_from_json(value: &serde_json::Value) -> Option<Vec<String>> {
    let arr = value.as_array()?;
    let symbols: Vec<String> = arr
        .iter()
        .filter_map(|v| v.as_str())
        .map(|s| s.trim().to_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    (!symbols.is_empty()).then_some(symbols)
}

fn ladder_from_json(value: &serde_json::Value) -> Option<String> {
    let arr = value.as_array()?;
    let mut labels = Vec::new();
    for item in arr {
        let raw = item.as_str()?;
        labels.push(timeframe_label(parse_timeframe(raw)?).to_string());
    }
    (!labels.is_empty()).then(|| labels.join(","))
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

fn normalize_loaded_candle_symbol(requested: &str, candles: &mut [analytics_core::types::Candle]) {
    if candles.is_empty() {
        return;
    }
    let requested_deriv_code = ::market_data::deriv::code_for_namespaced(requested)
        .map(str::to_string)
        .or_else(|| ::market_data::deriv::code_for(requested).map(str::to_string));
    for candle in candles.iter_mut() {
        if candle.symbol == requested {
            continue;
        }
        let same_deriv = requested_deriv_code.as_ref().is_some_and(|code| {
            ::market_data::deriv::code_for_namespaced(&candle.symbol)
                .map(|c| c == code)
                .or_else(|| ::market_data::deriv::code_for(&candle.symbol).map(|c| c == code))
                .unwrap_or(false)
        });
        let case_only = candle.symbol.eq_ignore_ascii_case(requested);
        if same_deriv || case_only {
            candle.symbol = requested.to_string();
        }
    }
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
        let from = now_ns.saturating_sub(tf.nanos().saturating_mul(lookback as i64 + 2));
        let mut window = state
            .windows
            .candles(symbol, *tf, from, now_ns)
            .await
            .map_err(|e| {
                ApiError::internal(format!(
                    "failed to load candles for {symbol} {tf:?}: {e}"
                ))
            })?;
        normalize_loaded_candle_symbol(symbol, &mut window.candles);
        series.push((*tf, window.candles));
    }
    // Auxiliary frames feed APA and Alchemist without changing the bot ladder.
    for tf in analytics_core::apa::SOURCE_TIMEFRAMES.iter().copied().chain([Timeframe::H2]) {
        if series.iter().any(|(existing, _)| *existing == tf) { continue; }
        let bars = if tf == Timeframe::W1 { 120 } else { lookback.clamp(120, 500) };
        let from = now_ns.saturating_sub(tf.nanos().saturating_mul(bars as i64 + 2));
        if let Ok(mut window) = state.windows.candles_capped(symbol, tf, from, now_ns, bars).await {
            normalize_loaded_candle_symbol(symbol, &mut window.candles);
            series.push((tf, window.candles));
        }
    }
    Ok(series)
}

/// Load real executed trade ticks for each series window from the live tape.
///
/// The tape only retains recent trades (`docs/04` forbids storing them), so
/// older frames legitimately come back empty. Order-flow slaves treat an empty
/// slice as unavailable, never as neutral.
fn load_trades(
    state: &AppState,
    symbol: &str,
    ladder: &[Timeframe],
    series: &[(Timeframe, Vec<analytics_core::types::Candle>)],
) -> Vec<(Timeframe, Vec<analytics_core::types::Trade>)> {
    let mut trades_by_timeframe = Vec::with_capacity(ladder.len());
    for (tf, candles) in series.iter().filter(|(tf, _)| ladder.contains(tf)) {
        let trades = match (candles.first(), candles.last()) {
            (Some(first), Some(last)) => {
                let from = first.open_time;
                let to = last.open_time.saturating_add(last.timeframe.nanos());
                state.windows.trades(symbol, from, to)
            }
            _ => Vec::new(),
        };
        trades_by_timeframe.push((*tf, trades));
    }
    trades_by_timeframe
}

/// How far back economic releases stay relevant to the platform bot's
/// `concept_econ` slave (monthly releases remain in scope through a cycle).
const ECON_LOOKBACK_NS: i64 = 45 * 24 * 3_600_000_000_000;

/// Load economic release concept events from the platform econ store without
/// looking ahead: only releases at or before `now_ns` are passed to analysis.
fn load_recent_econ_concepts(
    state: &AppState,
    now_ns: i64,
) -> Vec<market_data::concepts::ConceptEvent> {
    crate::econ_routes::concept_events(
        &state.econ,
        "5m",
        now_ns.saturating_sub(ECON_LOOKBACK_NS),
        now_ns,
    )
}

/// PAT used for platform-owned Deriv automation. One env key only.
fn platform_deriv_pat() -> Option<String> {
    std::env::var("PLATFORM_ALGO_DERIV_PAT")
        .ok()
        .or_else(|| std::env::var("DERIV_API_TOKEN").ok())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Default Deriv instrument universe for a platform Deriv bot.
fn default_deriv_symbols() -> Vec<String> {
    ["R_75", "R_100", "R_50"]
        .into_iter()
        .filter_map(::market_data::deriv::namespaced_symbol_for)
        .collect()
}

/// A resolved Deriv execution account (never exposes the PAT in logs/API).
#[derive(Debug, Clone)]
struct ResolvedDerivAccount {
    account_id: String,
    currency: String,
    environment: String,
    token: String,
}

/// Resolve the Deriv account a platform bot should read/trade.
///
/// Preference order: explicit persisted account selection (matching its stored
/// environment), env override account id, then the first discovered demo
/// account. Real accounts are fail-closed unless explicitly persisted as real.
async fn resolve_platform_deriv_account(
    state: &AppState,
    selected_account_id: Option<&str>,
    selected_environment: Option<&str>,
    broker_account_ref: Option<&str>,
) -> Result<ResolvedDerivAccount, String> {
    let stored_account = selected_account_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let stored_environment = selected_environment
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(pat) = platform_deriv_pat() {
        let discovered = ::market_data::deriv::DerivClient::from_env()
            .accounts(&pat)
            .await
            .map_err(|e| format!("Deriv account discovery failed: {e}"))?;
        let env_override = std::env::var("PLATFORM_ALGO_DERIV_ACCOUNT_ID")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let requested = stored_account.as_ref().or(env_override.as_ref());
        let chosen = if let Some(req) = requested {
            let found = discovered
                .iter()
                .find(|a| &a.account_id == req)
                .ok_or_else(|| format!("requested Deriv account {req} not found for PAT"))?;
            if stored_account.is_some() {
                let expected = found.environment();
                let stored_env = stored_environment.as_deref().unwrap_or("");
                if !stored_env.eq_ignore_ascii_case(expected) {
                    return Err(format!(
                        "stored Deriv environment '{stored_env}' does not match account {req} ({expected})"
                    ));
                }
            }
            found
        } else {
            discovered
                .iter()
                .find(|a| a.is_demo())
                .ok_or_else(|| {
                    "Deriv PAT has no demo account; select a Deriv account in the platform admin UI"
                        .to_string()
                })?
        };
        let environment = chosen.environment().to_string();
        if environment == "real" {
            let confirmed = stored_account.is_some()
                && stored_environment
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("real"));
            if !confirmed {
                return Err("platform automation refuses real Deriv account unless explicitly selected and confirmed in the platform admin UI".to_string());
            }
        }
        return Ok(ResolvedDerivAccount {
            account_id: chosen.account_id.clone(),
            currency: chosen.currency.clone().unwrap_or_else(|| "USD".to_string()),
            environment,
            token: pat,
        });
    }

    // Legacy fallback: a verified broker_accounts row + BROKER_KEK.
    let db = state
        .db
        .as_ref()
        .ok_or_else(|| "database unavailable for Deriv platform execution".to_string())?;
    let vault = state
        .vault
        .as_ref()
        .ok_or_else(|| "BROKER_KEK is not set for Deriv platform execution".to_string())?;
    let user_id_raw = std::env::var("PLATFORM_ALGO_DERIV_DEMO_USER_ID").map_err(|_| {
        "Set PLATFORM_ALGO_DERIV_PAT (recommended) or PLATFORM_ALGO_DERIV_DEMO_USER_ID+BROKER_ACCOUNT_ID"
            .to_string()
    })?;
    let broker_id_raw = std::env::var("PLATFORM_ALGO_DERIV_DEMO_BROKER_ACCOUNT_ID")
        .ok()
        .or_else(|| broker_account_ref.map(str::to_string))
        .ok_or_else(|| "PLATFORM_ALGO_DERIV_DEMO_BROKER_ACCOUNT_ID not set".to_string())?;
    let user_id = uuid::Uuid::parse_str(user_id_raw.trim())
        .map_err(|e| format!("invalid PLATFORM_ALGO_DERIV_DEMO_USER_ID: {e}"))?;
    let broker_id = uuid::Uuid::parse_str(broker_id_raw.trim())
        .map_err(|e| format!("invalid Deriv broker account id: {e}"))?;
    let row = db::broker_accounts::get_broker_account(db.pool(), user_id, broker_id)
        .await
        .map_err(|e| format!("load Deriv broker account failed: {e}"))?
        .ok_or_else(|| "configured Deriv broker account not found".to_string())?;
    if row.venue != "deriv" {
        return Err("configured broker account is not a Deriv account".to_string());
    }
    if row.status != "verified" {
        return Err(format!(
            "configured Deriv broker account status is {}",
            row.status
        ));
    }
    let selection = crate::broker_routes::resolve_deriv_selection(&row.permissions, None)
        .map_err(|e| format!("Deriv account selection invalid: {}", e.message()))?;
    if selection.environment != "demo" {
        return Err(format!(
            "platform automation refuses non-demo Deriv account ({})",
            selection.environment
        ));
    }
    let stored = db::broker_accounts::broker_account_secrets(db.pool(), user_id, row.id)
        .await
        .map_err(|e| format!("load Deriv broker secret failed: {e}"))?
        .ok_or_else(|| "Deriv broker secret not found".to_string())?;
    let scope = trading_engine::SecretScope::new(user_id, &stored.venue);
    let credentials = vault
        .open_credentials(
            &scope,
            &trading_engine::SealedCredentials {
                key_ciphertext: stored.key_ciphertext,
                secret_ciphertext: stored.secret_ciphertext,
                kek_fingerprint: stored.kek_fingerprint,
            },
        )
        .map_err(|e| format!("open Deriv broker secret failed: {e}"))?;
    Ok(ResolvedDerivAccount {
        account_id: selection.account_id,
        currency: selection.currency,
        environment: selection.environment,
        token: credentials.key().to_string(),
    })
}

/// Merged, deduplicated Deriv profit table plus open portfolio at one point.
#[derive(Debug, Clone)]
struct DerivVenueSnapshot {
    account_id: String,
    environment: String,
    currency: Option<String>,
    balance: f64,
    open_pnl: f64,
    open_stake: f64,
    open_contracts: Vec<::market_data::deriv_trade::OpenContract>,
    closed_contracts: Vec<::market_data::deriv_trade::ClosedContract>,
    realized_pnl: f64,
    fetched_at_ns: i64,
    warnings: Vec<String>,
}

/// Short-lived cache so repeated dashboard polls do not pressure Deriv OTP.
#[derive(Debug, Clone)]
struct CachedDerivSnapshot {
    fetched_at_ns: i64,
    snapshot: DerivVenueSnapshot,
}

const DERIV_SNAPSHOT_TTL_NS: i64 = 15 * 1_000_000_000;

static DERIV_SNAPSHOT_CACHE: LazyLock<StdMutex<HashMap<String, CachedDerivSnapshot>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

fn derive_snapshot_cache_key(bot: &db::platform_algo::PlatformAlgoBotRow) -> String {
    format!(
        "{}:{}:{}:{}",
        bot.id,
        bot.deriv_account_id.as_deref().unwrap_or(""),
        bot.deriv_environment.as_deref().unwrap_or(""),
        bot.broker_account_ref.as_deref().unwrap_or("")
    )
}

/// Merge profit-table rows per contract id. Deriv sometimes returns separate
/// buy/sell rows for one contract; combine them into one closed contract.
fn normalize_closed_contract(
    mut row: ::market_data::deriv_trade::ClosedContract,
) -> ::market_data::deriv_trade::ClosedContract {
    let action = row
        .action
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if action == "buy" {
        if row.buy_price.is_none() {
            row.buy_price = row.amount;
        }
        if row.purchase_time.is_none() {
            row.purchase_time = row.date;
        }
    } else if action == "sell" {
        if row.sell_price.is_none() {
            row.sell_price = row.amount;
        }
        if row.sell_time.is_none() {
            row.sell_time = row.date;
        }
    } else {
        if row.buy_price.is_none() && row.sell_price.is_none() {
            row.buy_price = row.amount;
        }
        if row.sell_time.is_none() {
            row.sell_time = row.date;
        }
    }
    row
}

fn merge_closed_contracts(
    rows: Vec<::market_data::deriv_trade::ClosedContract>,
) -> Vec<::market_data::deriv_trade::ClosedContract> {
    let mut merged: BTreeMap<u64, ::market_data::deriv_trade::ClosedContract> = BTreeMap::new();
    for raw in rows {
        let row = normalize_closed_contract(raw);
        match merged.get_mut(&row.contract_id) {
            Some(existing) => {
                if existing.buy_price.is_none() {
                    existing.buy_price = row.buy_price;
                }
                if row.sell_price.is_some() {
                    existing.sell_price = row.sell_price;
                }
                if row.profit.is_some() {
                    existing.profit = row.profit;
                }
                if existing.payout.is_none() {
                    existing.payout = row.payout;
                }
                if row.profit_percentage.is_some() {
                    existing.profit_percentage = row.profit_percentage;
                }
                if existing.purchase_time.is_none() {
                    existing.purchase_time = row.purchase_time;
                }
                if row.sell_time.is_some() {
                    existing.sell_time = row.sell_time;
                }
                if existing.contract_type.is_none() {
                    existing.contract_type = row.contract_type;
                }
                if existing.symbol.is_none() {
                    existing.symbol = row.symbol;
                }
                if existing.shortcode.is_none() {
                    existing.shortcode = row.shortcode;
                }
                if existing.longcode.is_none() {
                    existing.longcode = row.longcode;
                }
                if existing.currency.is_none() {
                    existing.currency = row.currency;
                }
                if existing.entry_spot.is_none() {
                    existing.entry_spot = row.entry_spot;
                }
                if existing.exit_spot.is_none() {
                    existing.exit_spot = row.exit_spot;
                }
            }
            None => {
                merged.insert(row.contract_id, row);
            }
        }
    }
    let mut out: Vec<::market_data::deriv_trade::ClosedContract> = merged.into_values().collect();
    for row in &mut out {
        // Derive missing stake/exit/PnL figures from any two known values so
        // statement-style rows (amount-only) still produce a complete trade.
        if row.buy_price.is_none() {
            if let (Some(sell), Some(profit)) = (row.sell_price, row.profit) {
                row.buy_price = Some(sell - profit);
            } else if let Some(profit) = row.profit {
                if row.payout.is_some() {
                    row.buy_price = Some(0.0_f64.max(-profit));
                }
            }
        }
        if row.sell_price.is_none() {
            if let (Some(buy), Some(profit)) = (row.buy_price, row.profit) {
                row.sell_price = Some(buy + profit);
            }
        }
        if row.profit.is_none() {
            if let (Some(buy), Some(sell)) = (row.buy_price, row.sell_price) {
                row.profit = Some(sell - buy);
            }
        }
        if row.sell_time.is_none() {
            row.sell_time = row.date.or(row.purchase_time);
        }
        if row.purchase_time.is_none() {
            row.purchase_time = row.date;
        }
    }
    out.sort_by_key(|r| r.sell_time.or(r.purchase_time).unwrap_or(0));
    out
}

fn invalidate_deriv_snapshot_cache(bot: &db::platform_algo::PlatformAlgoBotRow) {
    let key = derive_snapshot_cache_key(bot);
    if let Ok(mut cache) = DERIV_SNAPSHOT_CACHE.lock() {
        cache.remove(&key);
    }
}

/// Fetch (or reuse a 15s cached) Deriv account snapshot for a Deriv bot.
async fn fetch_deriv_snapshot(
    state: &AppState,
    bot: &db::platform_algo::PlatformAlgoBotRow,
    force: bool,
) -> Result<(DerivVenueSnapshot, bool), String> {
    let key = derive_snapshot_cache_key(bot);
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    if !force {
        if let Ok(cache) = DERIV_SNAPSHOT_CACHE.lock() {
            if let Some(entry) = cache.get(&key) {
                if now_ns.saturating_sub(entry.fetched_at_ns) <= DERIV_SNAPSHOT_TTL_NS {
                    return Ok((entry.snapshot.clone(), true));
                }
            }
        }
    }
    let resolved = resolve_platform_deriv_account(
        state,
        bot.deriv_account_id.as_deref(),
        bot.deriv_environment.as_deref(),
        bot.broker_account_ref.as_deref(),
    )
    .await?;
    let gateway = ::market_data::deriv_trade::DerivTradingGateway::from_env();
    let expected_currency = if resolved.currency.trim().is_empty() {
        None
    } else {
        Some(resolved.currency.clone())
    };
    let (verified, (open_contracts, raw_closed, closed_warning)) = gateway
        .session_checked(
            &resolved.account_id,
            &resolved.token,
            Some(&resolved.environment),
            expected_currency.as_deref(),
            |mut session| {
                Box::pin(async move {
                    let open = session.portfolio().await?;
                    let (closed, warning) = match session.profit_table(1000).await {
                        Ok(rows) => (rows, None),
                        Err(e) => (Vec::new(), Some(format!("Deriv profit_table unavailable: {e}"))),
                    };
                    Ok((open, closed, warning))
                })
            },
        )
        .await
        .map_err(|e| format!("Deriv account sync failed: {e}"))?;
    let closed_contracts = merge_closed_contracts(raw_closed);
    let realized_pnl = closed_contracts
        .iter()
        .map(|c| c.profit.unwrap_or(0.0))
        .sum::<f64>();
    let open_pnl = open_contracts
        .iter()
        .map(|c| c.profit.unwrap_or(0.0))
        .sum::<f64>();
    let open_stake = open_contracts
        .iter()
        .map(|c| c.buy_price.unwrap_or(0.0))
        .sum::<f64>();
    let mut warnings = Vec::new();
    if let Some(w) = closed_warning {
        warnings.push(w);
    }
    let snapshot = DerivVenueSnapshot {
        account_id: verified.account_id.clone(),
        environment: verified.environment.clone(),
        currency: verified.currency.clone(),
        balance: verified.balance,
        open_pnl,
        open_stake,
        open_contracts,
        closed_contracts,
        realized_pnl,
        fetched_at_ns: chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
        warnings,
    };
    if let Ok(mut cache) = DERIV_SNAPSHOT_CACHE.lock() {
        cache.insert(
            key,
            CachedDerivSnapshot {
                fetched_at_ns: snapshot.fetched_at_ns,
                snapshot: snapshot.clone(),
            },
        );
    }
    Ok((snapshot, false))
}

fn env_paper_capital() -> f64 {
    std::env::var("PLATFORM_ALGO_PAPER_CAPITAL")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(DEFAULT_PAPER_CAPITAL)
}

pub(crate) fn exec_config_from_env() -> PaperExecutionConfig {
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
    // Deterministic hedge rule. Off unless PLATFORM_ALGO_HEDGE_ENABLED=true,
    // so an existing deployment keeps its current behaviour.
    if std::env::var("PLATFORM_ALGO_HEDGE_ENABLED").ok().as_deref() == Some("true") {
        cfg.hedge.enabled = true;
    }
    for (name, slot) in [
        ("PLATFORM_ALGO_HEDGE_TRIGGER_PCT", &mut cfg.hedge.trigger_pct),
        ("PLATFORM_ALGO_HEDGE_RATIO", &mut cfg.hedge.ratio),
        ("PLATFORM_ALGO_HEDGE_STOP_PCT", &mut cfg.hedge.stop_pct),
        ("PLATFORM_ALGO_HEDGE_TARGET_PCT", &mut cfg.hedge.target_pct),
    ] {
        if let Some(parsed) = std::env::var(name).ok().and_then(|v| v.trim().parse::<f64>().ok()) {
            if parsed.is_finite() && parsed > 0.0 {
                *slot = parsed;
            }
        }
    }
    if cfg.hedge.enabled && !cfg.hedge.is_usable() {
        tracing::warn!("platform algo hedge rule disabled: parameters are out of range");
        cfg.hedge = platform_algo::HedgeRule::default();
    }
    cfg
}

/// Overlay a stored per-bot execution config (written by the strategy lab).
///
/// Only a complete `PaperExecutionConfig` document replaces the env-derived
/// defaults; anything else leaves the environment in charge.
pub(crate) fn apply_stored_execution(cfg: &mut PaperExecutionConfig, stored: &serde_json::Value) {
    if !stored.is_object() {
        return;
    }
    if let Ok(parsed) = serde_json::from_value::<PaperExecutionConfig>(stored.clone()) {
        *cfg = parsed;
    }
}

pub(crate) fn config_from_row(
    row: &db::platform_algo::PlatformAlgoBotRow,
    symbols: Vec<String>,
) -> PlatformBotConfig {
    let mut cfg = PlatformBotConfig::paper_v1(row.name.clone(), row.venue.clone(), symbols);
    if let Some(ladder) = ladder_from_json(&row.ladder) {
        if let Ok(frames) = parse_ladder(&ladder) {
            cfg.ladder = frames.iter().map(|tf| timeframe_label(*tf).to_string()).collect();
        }
    }
    cfg.mode = match row.mode.as_str() {
        "live" => platform_algo::BotMode::Live,
        _ => platform_algo::BotMode::Paper,
    };
    cfg.status = match row.status.as_str() {
        "active" => BotStatus::Active,
        "paused" => BotStatus::Paused,
        _ => BotStatus::Killed,
    };
    cfg.kill_switch = row.kill_switch;
    cfg.broker_account_ref = row.broker_account_ref.clone();
    cfg.deriv_account_id = row.deriv_account_id.clone();
    cfg.deriv_environment = row.deriv_environment.clone();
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
    if let Ok(stored) = serde_json::from_value::<Vec<platform_algo::SlaveSpec>>(row.slaves.clone()) {
        if !stored.is_empty() {
            for spec in &mut cfg.slaves {
                if let Some(saved) = stored.iter().find(|s| s.id == spec.id) {
                    *spec = saved.clone();
                }
            }
            // Runtime-registered lab strategies are not part of the built-in
            // roster. Appending them keeps a deployed lab slave in the bot's
            // configuration instead of silently dropping it.
            for saved in &stored {
                if !cfg.slaves.iter().any(|spec| spec.id == saved.id) {
                    cfg.slaves.push(saved.clone());
                }
            }
        }
    }
    if row.mode != "paper" {
        for spec in cfg.slaves.iter_mut().filter(|s| s.id == "neural_research" || s.id == "kronos" || s.id == "alchemist_msnr" || s.id == "apa_trading_physiology" || s.id == "flipping_markets") {
            spec.vote_eligible = false;
        }
    }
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
            leg: PositionLeg::from_label(&row.leg),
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
    database: &std::sync::Arc<db::Database>,
    bot_id: uuid::Uuid,
    run_id: uuid::Uuid,
    decision_id: Option<uuid::Uuid>,
    outcome: &ExecutionOutcome,
) -> Result<usize, String> {
    let mut persisted = 0usize;
    for order in &outcome.orders {
        let order_id = db::platform_algo::insert_order(
            database.pool(),
            &db::platform_algo::NewPlatformOrder::paper(
                bot_id,
                Some(run_id),
                decision_id,
                order.client_order_id.clone(),
                order.symbol.clone(),
                order.action.as_str().to_string(),
                order.side.as_str().to_string(),
                order.quantity,
                order.price,
                order.notional,
                order.fee,
                "filled".to_string(),
                Some(order.reason.clone()),
                serde_json::json!({
                    "stop_loss": order.stop_loss,
                    "take_profit": order.take_profit,
                }),
                Some(order.filled_at_ns),
            ),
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
                            leg: order.leg.as_str().to_string(),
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
                    if order.leg == PositionLeg::Primary {
                        platform_algo_draw_setup(
                            database,
                            &pos.symbol,
                            pos.side.as_str(),
                            pos.entry_price,
                            pos.stop_loss,
                            pos.take_profit,
                            None,
                        )
                        .await;
                    }
                }
            }
            platform_algo::OrderAction::Exit => {
                if let Some(closed) = &outcome.closed {
                    let open_row = db::platform_algo::get_open_position_leg(
                        database.pool(),
                        bot_id,
                        &order.symbol,
                        order.leg.as_str(),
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
                    if order.leg == PositionLeg::Primary {
                        if let Some(user_id) = platform_algo_draw_user_id() {
                            platform_algo_remove_setup_drawings(database, user_id, &order.symbol).await;
                        }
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
    _admin: PlatformAdmin,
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
    let trades = load_trades(&state, &symbol, &ladder, &series);
    let econ_events = load_recent_econ_concepts(&state, now_ns);
    let mut cfg = PlatformBotConfig::paper_v1(PLATFORM_BOT_NAME, "binance", vec![symbol.clone()]);
    cfg.ladder = ladder.iter().map(|tf| timeframe_label(*tf).to_string()).collect();
    let research = load_research(&state, &symbol, &ladder, &series, now_ns).await;
    let decision = analyze_in_worker(
        &cfg,
        &symbol,
        now_ns,
        &series,
        &trades,
        &econ_events,
        Some(&research),
        Vec::new(),
        Some(&state.metrics),
    ).await;

    Ok(Json(serde_json::json!({
        "symbol": symbol,
        "as_of_ns": now_ns,
        "ladder": ladder.iter().map(|tf| timeframe_label(*tf)).collect::<Vec<_>>(),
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
    /// Explicit persisted platform bot to run. Used by the scheduler to run
    /// the operator-selected active bot (and its venue/account binding).
    pub bot_id: Option<uuid::Uuid>,
}

/// Run one platform-algo cycle over symbols (paper). Optionally persists
/// runs/reports/decisions and paper orders/positions.
pub async fn run_once(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<RunOnceRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    run_once_inner(state, req).await
}

fn max_symbols_per_run() -> usize {
    std::env::var("PLATFORM_ALGO_MAX_SYMBOLS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(50)
}

/// Single-flight inner runner shared by the HTTP handler and the scheduler.
/// Does not perform HTTP authentication; callers are trusted in-process (the
/// scheduler) or already gated by [`PlatformAdmin`].
pub async fn run_once_inner(
    state: AppState,
    req: RunOnceRequest,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _run_guard = state.platform_algo.try_begin_run()?;
    let symbols: Vec<String> = req
        .symbols
        .iter()
        .map(|s| {
            let trimmed = s.trim();
            // Preserve namespaced venue symbols (e.g. DERIV:Volatility 75); their
            // instrument segment is case-sensitive in our canonical mapping.
            if trimmed.contains(':') {
                trimmed.to_string()
            } else {
                trimmed.to_uppercase()
            }
        })
        .filter(|s| !s.is_empty())
        .collect();
    if symbols.is_empty() {
        return Err(ApiError::bad_request(
            "INVALID_SYMBOLS",
            "symbols is required",
        ));
    }
    let max_symbols = max_symbols_per_run();
    if symbols.len() > max_symbols {
        return Err(ApiError::bad_request(
            "TOO_MANY_SYMBOLS",
            format!(
                "run requested {} symbols; limit is {max_symbols} (PLATFORM_ALGO_MAX_SYMBOLS)",
                symbols.len()
            ),
        ));
    }
    let ladder = parse_ladder(&req.ladder.unwrap_or_else(|| "4h,1h,15m,5m".to_string()))?;
    let lookback = req.lookback.unwrap_or(200).clamp(50, 500);
    let venue = req.venue.unwrap_or_else(|| "binance".to_string());
    let persist = req.persist.unwrap_or(true);
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let mut exec_cfg = exec_config_from_env();

    let db = state.db.clone();
    let run_started = std::time::Instant::now();
    let (bot_id, run_id, mut bot_cfg, bot_key, mut portfolio, bot_row) = if persist {
        let Some(db) = db.as_ref() else {
            return Err(ApiError::bad_request(
                "DB_UNAVAILABLE",
                "database is not configured; set persist=false for dry run",
            ));
        };
        let existing_bot = if let Some(requested_id) = req.bot_id {
            Some(
                db::platform_algo::get_bot(db.pool(), requested_id)
                    .await
                    .map_err(|e| ApiError::internal(format!("load bot failed: {e}")))?
                    .ok_or_else(|| {
                        ApiError::not_found(format!("platform bot {requested_id} not found"))
                    })?,
            )
        } else {
            db::platform_algo::find_bot_by_name(db.pool(), PLATFORM_BOT_NAME, &venue)
                .await
                .map_err(|e| ApiError::internal(format!("find bot failed: {e}")))?
        };
        let mut bot = match existing_bot {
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
                    ladder.iter().map(|t| timeframe_label(*t)).collect::<Vec<_>>(),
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
                        deriv_account_id: None,
                        deriv_environment: None,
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
            Some(bot.clone()),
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
            None,
        )
    };

    bot_cfg.ladder = ladder.iter().map(|tf| timeframe_label(*tf).to_string()).collect();
    // Lab-deployed strategies vote alongside the built-in roster, and a stored
    // per-bot execution config (hedge rule) overrides the environment.
    let lab_specs = match db.as_ref() {
        Some(database) => crate::platform_algo_lab::promoted_specs(database).await,
        None => Vec::new(),
    };
    for spec in &lab_specs {
        match bot_cfg.slaves.iter_mut().find(|existing| existing.id == spec.id) {
            Some(existing) => {
                // A promoted lab strategy is active by definition; the lab
                // table is the source of truth, not the stored bot row.
                existing.enabled = true;
                existing.vote_eligible = spec.vote_eligible;
            }
            None => bot_cfg.slaves.push(platform_algo::adapters::dynamic::slave_spec(spec)),
        }
    }
    if let (Some(database), Some(bot_id)) = (db.as_ref(), bot_id) {
        if let Ok(stored) = db::platform_algo::bot_execution(database.pool(), bot_id).await {
            apply_stored_execution(&mut exec_cfg, &stored);
        }
    }
    let live_gate_cfg = platform_algo::live::LiveGateConfig::from_env();
    let live_arm_state = if persist && matches!(bot_cfg.mode, platform_algo::BotMode::Live) {
        if let (Some(database), Some(bot_id)) = (state.db.as_ref(), bot_id) {
            db::platform_algo::get_live_arm(database.pool(), bot_id)
                .await
                .ok()
                .flatten()
                .map(|a| platform_algo::live::LiveArmState {
                    bot_id: a.bot_id.to_string(),
                    armed: a.armed,
                    dry_run: a.dry_run,
                    expires_at_ns: a.expires_at,
                    max_notional_usd: a.max_notional_usd,
                    max_orders_per_run: a.max_orders_per_run.max(0) as u32,
                    reason: a.reason.clone(),
                })
        } else {
            None
        }
    } else {
        None
    };
    let mut live_orders_sent_this_run: u32 = 0;
    let loop_llm = crate::platform_algo_llm::LoopLlmConfig::from_env();
    let mut llm_calls_used: u32 = 0;

    let mut decisions = Vec::new();
    let mut telegram_activity = Vec::new();
    let mut errors = Vec::new();
    let mut last_prices: HashMap<String, f64> = HashMap::new();
    let econ_events = load_recent_econ_concepts(&state, now_ns);

    // For a Deriv bot, read the venue's open contracts (and which of them were
    // opened by this platform bot) once per cycle so we can avoid duplicate
    // entries and close the right contract id on a SELL signal.
    let mut deriv_open_contracts: Vec<::market_data::deriv_trade::OpenContract> = Vec::new();
    let mut deriv_owned_contract_ids: HashSet<String> = HashSet::new();
    if persist && bot_cfg.venue.eq_ignore_ascii_case("deriv") {
        if let Some(bot_row) = bot_row.as_ref() {
            match fetch_deriv_snapshot(&state, bot_row, true).await {
                Ok((snapshot, _)) => {
                    deriv_open_contracts = snapshot.open_contracts;
                }
                Err(e) => {
                    record_run_error(&state.metrics, "deriv_snapshot");
                    errors.push(serde_json::json!({
                        "stage": "deriv_snapshot",
                        "error": e
                    }));
                }
            }
        }
        if let (Some(database), Some(bot_id)) = (db.as_ref(), bot_id) {
            if let Ok(rows) = db::platform_algo::list_orders(database.pool(), bot_id, 1000).await {
                for row in rows {
                    if row.action.eq_ignore_ascii_case("entry") {
                        if let Some(vid) = row.venue_order_id.filter(|v| !v.trim().is_empty()) {
                            deriv_owned_contract_ids.insert(vid);
                        }
                    }
                }
            }
        }
    }
    for symbol in &symbols {
        match load_series(&state, symbol, &ladder, lookback, now_ns).await {
            Ok(series) => {
                let trades = load_trades(&state, symbol, &ladder, &series);
                let research = load_research(&state, symbol, &ladder, &series, now_ns).await;
                let mut decision = analyze_in_worker(
                    &bot_cfg,
                    symbol,
                    now_ns,
                    &series,
                    &trades,
                    &econ_events,
                    Some(&research),
                    platform_algo::adapters::dynamic::from_specs(&lab_specs),
                    Some(&state.metrics),
                ).await;
                if let Some(llm) = loop_llm.as_ref() {
                    if llm_calls_used < llm.max_calls_per_run {
                        let has_open_position = portfolio
                            .position_for(&symbol.to_uppercase())
                            .is_some()
                            || !deriv_owned_contract_ids.is_empty();
                        let frames = crate::platform_algo_llm::price_frames(&series, &ladder);
                        let brief = crate::platform_algo_llm::build_brief(
                            symbol,
                            &decision,
                            &frames,
                            has_open_position,
                            None,
                        );
                        match llm.review(&brief).await {
                            Ok(verdict) => {
                                llm_calls_used += 1;
                                let applied = crate::platform_algo_llm::apply_verdict(
                                    &mut decision,
                                    &verdict,
                                    llm.min_confidence,
                                    has_open_position,
                                );
                                tracing::info!(
                                    %symbol,
                                    ?applied,
                                    model = %llm.label(),
                                    "platform algo loop llm review applied"
                                );
                            }
                            Err(error) => {
                                tracing::warn!(
                                    %symbol,
                                    %error,
                                    "platform algo loop llm unavailable; deterministic decision kept"
                                );
                                if let Some(object) = decision.explanation.as_object_mut() {
                                    object.insert(
                                        "llm".to_string(),
                                        serde_json::json!({"available": false, "error": error}),
                                    );
                                }
                            }
                        }
                    }
                }
                if let Some(price) = series
                    .iter()
                    .filter(|(tf, _)| ladder.contains(tf))
                    .min_by_key(|(tf, _)| tf.nanos())
                    .and_then(|(_, candles)| candles.last())
                    .map(|c| c.close)
                    .filter(|p| p.is_finite() && *p > 0.0)
                {
                    last_prices.insert(symbol.clone(), price);
                }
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
                            record_run_error(&state.metrics, "slave_report_persist");
                            record_execution_failure(&state.metrics, "slave_report_persist");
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
                            record_run_error(&state.metrics, "decision_persist");
                            record_execution_failure(&state.metrics, "decision_persist");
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

                let finest = series.iter().filter(|(tf, _)| ladder.contains(tf)).min_by_key(|(tf, _)| tf.nanos());
                let mut hedge_bar: Option<PriceBar> = None;
                let (outcome, execution_mode_label) = match finest.and_then(|(tf, candles)| {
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
                    Some((_, bar)) => {
                        hedge_bar = Some(bar);
                        if bot_cfg.kill_switch || !matches!(bot_cfg.status, BotStatus::Active) {
                            (
                                ExecutionOutcome::blocked("bot is not active or kill switch is engaged; execution skipped"),
                                "blocked",
                            )
                        } else if bot_cfg.venue.eq_ignore_ascii_case("deriv") {
                            let notional = bot_cfg.capital * (bot_cfg.risk.max_position_pct / 100.0);
                            let open_contract = deriv_open_contracts
                                .iter()
                                .find(|c| open_contract_matches_symbol(c, symbol));
                            let owned_contract = open_contract.filter(|c| {
                                deriv_owned_contract_ids.contains(&c.contract_id.to_string())
                            });
                            // Deriv multipliers are contract entries (MULTUP), not spot
                            // position closes. Close an open contract by contract id only
                            // when it belongs to this platform bot; never stack a second
                            // MULTUP while one is already open.
                            let (intended_side, contract_id) = match decision.decision {
                                TradeDecision::Buy if open_contract.is_none() => {
                                    (Some(platform_algo::OrderSide::Buy), None)
                                }
                                TradeDecision::Sell => match owned_contract {
                                    Some(c) => {
                                        (Some(platform_algo::OrderSide::Sell), Some(c.contract_id))
                                    }
                                    None => (None, None),
                                },
                                _ => (None, None),
                            };
                            let reason = if intended_side.is_none() {
                                if decision.decision == TradeDecision::Sell && open_contract.is_some() {
                                    "deriv close blocked: open contract is not tracked as this platform bot's entry"
                                } else if decision.decision == TradeDecision::Buy && open_contract.is_some() {
                                    "deriv entry skipped: contract already open for symbol"
                                } else {
                                    "no actionable deriv order for decision/position state"
                                }
                            } else {
                                ""
                            };
                            let qty = match intended_side {
                                Some(platform_algo::OrderSide::Buy) => notional.max(1.0),
                                Some(platform_algo::OrderSide::Sell) => owned_contract
                                    .and_then(|c| c.buy_price)
                                    .unwrap_or_else(|| notional.max(1.0)),
                                None => 0.0,
                            };
                            if let Some(side) = intended_side {
                                let client_order_id = if side == platform_algo::OrderSide::Sell {
                                    format!(
                                        "palgo-deriv-close-{}-{}-{}-{}",
                                        bot_key,
                                        symbol.to_ascii_lowercase(),
                                        contract_id.unwrap_or(0),
                                        bar.bar_close_ns
                                    )
                                } else {
                                    format!(
                                        "palgo-deriv-open-{}-{}-{}-{}",
                                        bot_key,
                                        symbol.to_ascii_lowercase(),
                                        "buy",
                                        bar.bar_close_ns
                                    )
                                };
                                let send_result = if side == platform_algo::OrderSide::Sell {
                                    match contract_id {
                                        Some(cid) => close_deriv_contract(
                                            &state,
                                            bot_cfg.deriv_account_id.as_deref(),
                                            bot_cfg.deriv_environment.as_deref(),
                                            bot_cfg.broker_account_ref.as_deref(),
                                            cid,
                                            qty,
                                        )
                                        .await
                                        .map_err(|e| format!("deriv close failed: {e}")),
                                        None => Err("deriv close missing contract id".to_string()),
                                    }
                                } else {
                                    send_deriv_demo_market_order(
                                        &state,
                                        bot_cfg.deriv_account_id.as_deref(),
                                        bot_cfg.deriv_environment.as_deref(),
                                        bot_cfg.broker_account_ref.as_deref(),
                                        symbol,
                                        &client_order_id,
                                        side,
                                        qty,
                                    )
                                    .await
                                    .map_err(|e| format!("deriv entry failed: {e}"))
                                };
                                match send_result {
                                    Ok(sent) => {
                                        live_orders_sent_this_run = live_orders_sent_this_run.saturating_add(1);
                                        if let Some(bot_row) = bot_row.as_ref() {
                                            invalidate_deriv_snapshot_cache(bot_row);
                                        }
                                        let deriv_env = sent
                                            .deriv_environment
                                            .clone()
                                            .or_else(|| bot_cfg.deriv_environment.clone())
                                            .unwrap_or_else(|| "demo".to_string());
                                        let deriv_account = sent
                                            .deriv_account_id
                                            .clone()
                                            .or_else(|| bot_cfg.deriv_account_id.clone());
                                        telegram_activity.push(format!(
                                            "DERIV {} {} {} {} stake {:.2} @ {:.5} · status {} · order {}",
                                            deriv_env.to_ascii_uppercase(),
                                            if side == platform_algo::OrderSide::Sell { "close" } else { "open" },
                                            symbol,
                                            side.as_str(),
                                            qty,
                                            bar.close,
                                            sent.status,
                                            sent.venue_order_id.as_deref().unwrap_or("pending")
                                        ));
                                        if let (Some(db), Some(bot_id), Some(run_id)) = (db.as_ref(), bot_id, run_id) {
                                            let is_exit = side == platform_algo::OrderSide::Sell;
                                            let order_row = db::platform_algo::NewPlatformOrder {
                                                bot_id,
                                                run_id: Some(run_id),
                                                decision_id,
                                                client_order_id: client_order_id.clone(),
                                                symbol: symbol.clone(),
                                                action: if is_exit { "exit".to_string() } else { "entry".to_string() },
                                                side: if is_exit { "sell".to_string() } else { "buy".to_string() },
                                                quantity: sent.quantity,
                                                price: bar.close,
                                                notional: sent.quantity,
                                                fee: 0.0,
                                                status: sent.status.clone(),
                                                reason: Some(if is_exit { "deriv_close_contract".to_string() } else { "deriv_demo_market_order".to_string() }),
                                                metadata: serde_json::json!({
                                                    "decision": format!("{:?}", decision.decision),
                                                    "demo_only": !deriv_env.eq_ignore_ascii_case("real"),
                                                    "deriv_environment": deriv_env,
                                                    "deriv_account_id": deriv_account,
                                                    "contract_id": contract_id,
                                                }),
                                                filled_at_ns: sent.filled_at_ns,
                                                execution_mode: "live".to_string(),
                                                venue_order_id: sent.venue_order_id.clone(),
                                                live_dry_run: false,
                                                venue_response: sent.venue_response.clone(),
                                            };
                                            if let Err(e) = db::platform_algo::insert_order(db.pool(), &order_row).await {
                                                record_run_error(&state.metrics, "deriv_order_persist");
                                                errors.push(serde_json::json!({"symbol": symbol, "stage":"deriv_order_persist", "error": format!("{e}")}));
                                            }
                                        }
                                        (
                                            ExecutionOutcome::blocked(format!("deriv {} sent: status={} venue_order_id={}", if side == platform_algo::OrderSide::Sell { "close" } else { "entry" }, sent.status, sent.venue_order_id.clone().unwrap_or_default())),
                                            "deriv_live",
                                        )
                                    }
                                    Err(e) => {
                                        record_run_error(&state.metrics, "deriv_send");
                                        record_execution_failure(&state.metrics, "deriv_send");
                                        (
                                            ExecutionOutcome::blocked(e),
                                            "deriv_live",
                                        )
                                    }
                                }
                            } else {
                                (ExecutionOutcome::no_action(reason), "deriv_live")
                            }
                        } else if matches!(bot_cfg.mode, platform_algo::BotMode::Live) {
                            let notional = bot_cfg.capital * (bot_cfg.risk.max_position_pct / 100.0);
                            let gate = platform_algo::live::evaluate_live_gates(
                                &live_gate_cfg,
                                live_arm_state.as_ref(),
                                true,
                                &bot_cfg.venue,
                                now_ns,
                                notional,
                                live_orders_sent_this_run,
                            );
                            if gate.allow_live_send {
                                // Fail-closed live send path (spot-safe only).
                                let open = portfolio.position_for(symbol).cloned();
                                let intended_side = match (decision.decision, open.as_ref()) {
                                    (TradeDecision::Buy, None) => Some(platform_algo::OrderSide::Buy),
                                    (TradeDecision::Sell, Some(p)) if p.side == PositionSide::Long => {
                                        Some(platform_algo::OrderSide::Sell)
                                    }
                                    (TradeDecision::Sell, None) => None, // spot: no short entry
                                    (TradeDecision::Buy, Some(p)) if p.side == PositionSide::Short => {
                                        Some(platform_algo::OrderSide::Buy)
                                    }
                                    _ => None,
                                };
                                let qty = match (intended_side, open.as_ref()) {
                                    (Some(platform_algo::OrderSide::Buy), None) => {
                                        if bar.close > 0.0 { notional / bar.close } else { 0.0 }
                                    }
                                    (Some(platform_algo::OrderSide::Sell), Some(p)) => p.quantity,
                                    (Some(platform_algo::OrderSide::Buy), Some(p)) => p.quantity, // close short (if any)
                                    _ => 0.0,
                                };
                                let reason = if intended_side.is_none() {
                                    "live blocked: no spot-safe order for decision/position state".to_string()
                                } else if qty <= 0.0 || !qty.is_finite() {
                                    "live blocked: invalid quantity".to_string()
                                } else if !gate.reasons.is_empty() {
                                    // should not happen, but fail closed
                                    format!("live blocked: {}", gate.reasons.join("; "))
                                } else {
                                    String::new()
                                };
                                if let (Some(side), true) = (intended_side, reason.is_empty()) {
                                    let client_order_id = format!(
                                        "palgo-live-{}-{}-{}-{}-{}",
                                        bot_key,
                                        symbol.to_ascii_lowercase(),
                                        match decision.decision { TradeDecision::Buy => "buy", TradeDecision::Sell => "sell", _ => "na" },
                                        match side { platform_algo::OrderSide::Buy => "buy", platform_algo::OrderSide::Sell => "sell" },
                                        bar.bar_close_ns
                                    );
                                    match send_live_market_order(&bot_cfg.venue, symbol, &client_order_id, side, qty, bar.close).await {
                                        Ok(sent) => {
                                            live_orders_sent_this_run = live_orders_sent_this_run.saturating_add(1);
                                            telegram_activity.push(format!(
                                                "LIVE {} {} {} qty {:.8} @ {:.8} · status {} · order {}",
                                                if open.is_some() { "close" } else { "open" },
                                                symbol,
                                                side.as_str(),
                                                sent.quantity,
                                                bar.close,
                                                sent.status,
                                                sent.venue_order_id.as_deref().unwrap_or("pending")
                                            ));
                                            // Persist live order (idempotent by client_order_id).
                                            if let (Some(db), Some(bot_id), Some(run_id)) = (db.as_ref(), bot_id, run_id) {
                                                let order_row = db::platform_algo::NewPlatformOrder {
                                                    bot_id,
                                                    run_id: Some(run_id),
                                                    decision_id,
                                                    client_order_id: client_order_id.clone(),
                                                    symbol: symbol.clone(),
                                                    action: match open.as_ref() {
                                                        Some(_) => "exit".to_string(),
                                                        None => "entry".to_string(),
                                                    },
                                                    side: match side { platform_algo::OrderSide::Buy => "buy".to_string(), platform_algo::OrderSide::Sell => "sell".to_string() },
                                                    quantity: sent.quantity,
                                                    price: bar.close,
                                                    notional: sent.quantity * bar.close,
                                                    fee: 0.0,
                                                    status: sent.status.clone(),
                                                    reason: Some("live_market_order".to_string()),
                                                    metadata: serde_json::json!({"gate": gate, "decision": format!("{:?}", decision.decision), "requested_notional_cap": notional}),
                                                    filled_at_ns: sent.filled_at_ns,
                                                    execution_mode: "live".to_string(),
                                                    venue_order_id: sent.venue_order_id.clone(),
                                                    live_dry_run: false,
                                                    venue_response: sent.venue_response.clone(),
                                                };
                                                if let Err(e) = db::platform_algo::insert_order(db.pool(), &order_row).await {
                                                    record_run_error(&state.metrics, "live_order_persist");
                                                    record_execution_failure(&state.metrics, "live_order_persist");
                                                    errors.push(serde_json::json!({"symbol": symbol, "stage":"live_order_persist", "error": format!("{e}")}));
                                                }
                                            }
                                            (
                                                ExecutionOutcome::blocked(format!(
                                                    "live order sent: status={} venue_order_id={}",
                                                    sent.status,
                                                    sent.venue_order_id.clone().unwrap_or_default()
                                                )),
                                                "live",
                                            )
                                        }
                                        Err(e) => {
                                            record_run_error(&state.metrics, "live_send");
                                            record_execution_failure(&state.metrics, "live_send");
                                            (
                                                ExecutionOutcome::blocked(format!("live send failed: {e}")),
                                                "live",
                                            )
                                        }
                                    }
                                } else {
                                    (
                                        ExecutionOutcome::blocked(reason),
                                        "live_shadow",
                                    )
                                }
                            } else if gate.allow_shadow {
                                (
                                    ExecutionOutcome::blocked(format!(
                                        "live shadow (no order sent): {}",
                                        gate.reasons.join("; ")
                                    )),
                                    "live_shadow",
                                )
                            } else {
                                (
                                    ExecutionOutcome::blocked(format!(
                                        "live blocked: {}",
                                        gate.reasons.join("; ")
                                    )),
                                    "live_shadow",
                                )
                            }
                        } else {
                            (
                                execute_paper_decision(
                                    &mut portfolio,
                                    &bot_cfg,
                                    &exec_cfg,
                                    &bot_key,
                                    &decision,
                                    &bar,
                                    now_ns,
                                ),
                                "paper",
                            )
                        }
                    }
                    None => (ExecutionOutcome::no_action("no finest candle for execution"), "paper"),
                };
                record_execution(&state.metrics, &outcome);
                if execution_mode_label == "paper" {
                    if let Some(position) = outcome.opened.as_ref() {
                        telegram_activity.push(format!(
                            "PAPER opened {} {} qty {:.8} @ {:.8} · SL {:.8} · TP {:.8}",
                            symbol, position.side.as_str(), position.quantity,
                            position.entry_price, position.stop_loss, position.take_profit
                        ));
                    }
                    if let Some(trade) = outcome.closed.as_ref() {
                        telegram_activity.push(format!(
                            "PAPER closed {} {} qty {:.8} @ {:.8} · realized P/L {:+.2} · fees {:.2} · {}",
                            symbol, trade.side.as_str(), trade.quantity, trade.exit_price,
                            trade.realized_pnl, trade.fees, trade.exit_reason
                        ));
                    }
                }

                if let (Some(db), Some(bot_id), Some(run_id)) =
                    (db.as_ref(), bot_id, run_id)
                {
                    // For live shadow/blocked outcomes there is no paper fill to persist as
                    // a filled order; only paper execution persists orders/positions.
                    if execution_mode_label == "paper" {
                        if let Err(e) =
                            persist_execution(db, bot_id, run_id, decision_id, &outcome).await
                        {
                            record_run_error(&state.metrics, "execution_persist");
                            record_execution_failure(&state.metrics, "execution_persist");
                            errors.push(serde_json::json!({
                                "symbol": symbol,
                                "stage": "execution_persist",
                                "error": e
                            }));
                        }
                    }
                }

                // The deterministic hedge rule runs on the same bar, after the
                // primary decision, exactly as the backtester replays it.
                let mut hedge_execution: Option<ExecutionOutcome> = None;
                if execution_mode_label == "paper" {
                    if let Some(bar) = hedge_bar {
                        let hedge_outcome = manage_hedge_leg(
                            &mut portfolio,
                            &bot_cfg,
                            &exec_cfg,
                            &bot_key,
                            symbol,
                            &bar,
                            now_ns,
                        );
                        record_execution(&state.metrics, &hedge_outcome);
                        if let Some(position) = hedge_outcome.opened.as_ref() {
                            telegram_activity.push(format!(
                                "PAPER hedge opened {} {} qty {:.8} @ {:.8} · SL {:.8} · TP {:.8}",
                                symbol, position.side.as_str(), position.quantity,
                                position.entry_price, position.stop_loss, position.take_profit
                            ));
                        }
                        if let Some(trade) = hedge_outcome.closed.as_ref() {
                            telegram_activity.push(format!(
                                "PAPER hedge closed {} {} qty {:.8} @ {:.8} · realized P/L {:+.2} · {}",
                                symbol, trade.side.as_str(), trade.quantity, trade.exit_price,
                                trade.realized_pnl, trade.exit_reason
                            ));
                        }
                        if let (Some(database), Some(bot_id), Some(run_id)) = (db.as_ref(), bot_id, run_id) {
                            if let Err(e) = persist_execution(
                                database,
                                bot_id,
                                run_id,
                                decision_id,
                                &hedge_outcome,
                            )
                            .await
                            {
                                record_run_error(&state.metrics, "hedge_persist");
                                record_execution_failure(&state.metrics, "hedge_persist");
                                errors.push(serde_json::json!({
                                    "symbol": symbol,
                                    "stage": "hedge_persist",
                                    "error": e
                                }));
                            }
                        }
                        if hedge_outcome.status != platform_algo::ExecutionStatus::NoAction {
                            hedge_execution = Some(hedge_outcome);
                        }
                    }
                }

                decisions.push(serde_json::json!({
                    "symbol": symbol,
                    "decision": decision.decision,
                    "score": decision.score,
                    "confidence": decision.confidence,
                    "decision_id": decision_id,
                    "execution": outcome,
                    "execution_mode": execution_mode_label,
                    "hedge_execution": hedge_execution,
                }));
            }
            Err(e) => {
                record_run_error(&state.metrics, "load");
                record_execution_failure(&state.metrics, "load");
                errors.push(serde_json::json!({
                    "symbol": symbol,
                    "stage": "load",
                    "error": format!("{e:?}")
                }));
            }
        }
    }

    let run_status = if errors.is_empty() { "ok" } else { "error" };
    let duration_secs = run_started.elapsed().as_secs_f64();
    record_run(
        &state.metrics,
        run_status,
        duration_secs,
        decisions.len(),
    );
    if let Some(bot_id) = bot_id {
        record_run_timestamp(&state.metrics, &bot_id.to_string(), now_ns);
        record_portfolio(
            &state.metrics,
            &bot_id.to_string(),
            bot_cfg.capital,
            bot_cfg.risk.max_daily_loss_pct,
            bot_cfg.kill_switch,
            now_ns,
            &portfolio,
            &last_prices,
        );
    }

    if let (Some(db), Some(run_id)) = (db.as_ref(), run_id) {
        let status = run_status;
        let err = if errors.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&errors).unwrap_or_default())
        };
        if let Err(e) = db::platform_algo::finish_run(
            db.pool(),
            run_id,
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
            status,
            decisions.len() as i32,
            decisions.len() as i32,
            err.as_deref(),
        )
        .await
        {
            record_run_error(&state.metrics, "run_finish_persist");
            record_execution_failure(&state.metrics, "run_finish_persist");
            errors.push(serde_json::json!({
                "stage": "run_finish_persist",
                "error": format!("{e}")
            }));
        }
    }

    let status_every_sec = std::env::var("PLATFORM_ALGO_TELEGRAM_STATUS_SEC")
        .ok().and_then(|v| v.parse::<i64>().ok()).filter(|v| *v >= 60).unwrap_or(3600);
    static LAST_TELEGRAM_STATUS_NS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let last_status = LAST_TELEGRAM_STATUS_NS.load(std::sync::atomic::Ordering::Relaxed);
    let send_status = now_ns.saturating_sub(last_status) >= status_every_sec.saturating_mul(1_000_000_000);
    if !telegram_activity.is_empty() || send_status {
        LAST_TELEGRAM_STATUS_NS.store(now_ns, std::sync::atomic::Ordering::Relaxed);
        let mut lines = vec![format!(
            "Platform algo · {} · {} · run {} · {} symbols · {:.1}s",
            bot_cfg.venue, if matches!(bot_cfg.mode, platform_algo::BotMode::Live) { "LIVE" } else { "PAPER" },
            run_status, decisions.len(), duration_secs
        )];
        lines.extend(telegram_activity);
        let realized = portfolio.realized_pnl();
        let unrealized = portfolio.unrealized_pnl(&last_prices);
        if matches!(bot_cfg.mode, platform_algo::BotMode::Paper) {
            lines.push(format!(
                "Paper account · equity {:.2} · starting capital {:.2} · realized P/L {:+.2} · unrealized P/L {:+.2} · open positions {}",
                portfolio.equity(&last_prices), bot_cfg.capital, realized, unrealized,
                portfolio.open_positions().len()
            ));
        } else {
            lines.push(format!(
                "Live account · configured allocation {:.2} · open platform positions {} · realized P/L {:+.2}. Exchange balance is reported only by a fresh account snapshot.",
                bot_cfg.capital, portfolio.open_positions().len(), realized
            ));
            if let (Some(db), Some(bot_id)) = (db.as_ref(), bot_id) {
                if let Ok(Some(snapshot)) = db::platform_algo::latest_account_snapshot(db.pool(), bot_id).await {
                    let age_seconds = snapshot.get("created_at").and_then(serde_json::Value::as_i64)
                        .map(|at| (now_ns / 1_000_000_000).saturating_sub(at));
                    let freshness = match age_seconds {
                        Some(age) if age <= 300 => "fresh",
                        Some(_) => "stale",
                        None => "age unknown",
                    };
                    let balances = snapshot.get("balances").cloned().unwrap_or(serde_json::json!({}));
                    let positions = snapshot.get("positions").and_then(serde_json::Value::as_array).map_or(0, Vec::len);
                    lines.push(format!(
                        "Exchange account snapshot ({freshness}) · age {}s · balances {} · broker positions {} · drift {}",
                        age_seconds.unwrap_or(-1), balances, positions,
                        if snapshot.get("has_drift").and_then(serde_json::Value::as_bool).unwrap_or(false) { "detected" } else { "clear" }
                    ));
                }
            }
        }
        notify_platform_algo_telegram(lines.join("\n"));
    }

    Ok(Json(serde_json::json!({
        "ok": errors.is_empty(),
        "bot_id": bot_id,
        "run_id": run_id,
        "symbols_scanned": decisions.len(),
        "duration_secs": duration_secs,
        "decisions": decisions,
        "errors": errors,
    })))
}

pub(crate) fn require_db(state: &AppState) -> Result<Arc<db::Database>, ApiError> {
    state
        .db
        .as_ref()
        .cloned()
        .ok_or_else(|| ApiError::unavailable("database is not configured"))
}

fn default_venue() -> String {
    std::env::var("PLATFORM_ALGO_VENUE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "binance".to_string())
}

pub(crate) async fn resolve_bot(
    database: &db::Database,
    bot_id: Option<uuid::Uuid>,
    venue: Option<&str>,
) -> Result<db::platform_algo::PlatformAlgoBotRow, ApiError> {
    if let Some(bot_id) = bot_id {
        return db::platform_algo::get_bot(database.pool(), bot_id)
            .await
            .map_err(|e| ApiError::internal(format!("load bot failed: {e}")))?
            .ok_or_else(|| ApiError::not_found(format!("platform bot {bot_id} not found")));
    }
    if venue.is_none() {
        if let Some(active_id) = db::platform_algo::active_bot_id(database.pool())
            .await
            .map_err(|e| ApiError::internal(format!("load active bot failed: {e}")))?
        {
            if let Some(bot) = db::platform_algo::get_bot(database.pool(), active_id)
                .await
                .map_err(|e| ApiError::internal(format!("load active bot failed: {e}")))?
            {
                return Ok(bot);
            }
        }
    }
    let venue = venue
        .map(str::to_string)
        .unwrap_or_else(default_venue);
    db::platform_algo::find_bot_by_name(database.pool(), PLATFORM_BOT_NAME, &venue)
        .await
        .map_err(|e| ApiError::internal(format!("find bot failed: {e}")))?
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "no platform bot configured for venue {venue}; run run-once or pass bot_id"
            ))
        })
}

/// Query selecting a bot by id or venue (defaults to the platform venue).
#[derive(Debug, Deserialize)]
pub struct BotQuery {
    /// Explicit bot id.
    pub bot_id: Option<uuid::Uuid>,
    /// Venue to resolve `platform-master` by when `bot_id` is omitted.
    pub venue: Option<String>,
}

/// Query for list endpoints with optional bot selection and limit.
#[derive(Debug, Deserialize)]
pub struct ListQuery {
    /// Explicit bot id.
    pub bot_id: Option<uuid::Uuid>,
    /// Venue to resolve `platform-master` by when `bot_id` is omitted.
    pub venue: Option<String>,
    /// Maximum rows returned (clamped to 1..=500).
    pub limit: Option<i64>,
}

/// Query for decision history with optional symbol filter.
#[derive(Debug, Deserialize)]
pub struct DecisionsQuery {
    /// Explicit bot id.
    pub bot_id: Option<uuid::Uuid>,
    /// Venue to resolve `platform-master` by when `bot_id` is omitted.
    pub venue: Option<String>,
    /// Symbol filter.
    pub symbol: Option<String>,
    /// Maximum rows returned (clamped to 1..=500).
    pub limit: Option<i64>,
}

fn clamp_limit(limit: Option<i64>, default: i64) -> i64 {
    limit.unwrap_or(default).clamp(1, 500)
}

/// `GET /platform/algo/status` -- bot summaries, latest run, open positions,
/// realized PnL and whether a run is currently active.
pub async fn status(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bots = db::platform_algo::list_bots(database.pool(), 20)
        .await
        .map_err(|e| ApiError::internal(format!("list bots failed: {e}")))?;
    let active_bot_id = db::platform_algo::active_bot_id(database.pool())
        .await
        .ok()
        .flatten();
    let mut summaries = Vec::with_capacity(bots.len());
    for bot in bots {
        let latest_run = db::platform_algo::list_runs(database.pool(), bot.id, 1)
            .await
            .unwrap_or_default()
            .into_iter()
            .next();
        let open_positions = db::platform_algo::list_open_positions(database.pool(), bot.id)
            .await
            .map(|rows| rows.len())
            .unwrap_or(0);
        let realized_pnl = db::platform_algo::realized_pnl_total(database.pool(), bot.id)
            .await
            .unwrap_or(0.0);
        let is_active = active_bot_id == Some(bot.id);
        summaries.push(serde_json::json!({
            "active": is_active,
            "auto_trade": is_active && bot.status == "active" && !bot.kill_switch,
            "bot": bot,
            "latest_run": latest_run,
            "open_positions": open_positions,
            "realized_pnl": realized_pnl,
        }));
    }
    let scheduler_enabled =
        std::env::var("PLATFORM_ALGO_ENABLED").ok().as_deref() == Some("true");
    Ok(Json(serde_json::json!({
        "ok": true,
        "scheduler_enabled": scheduler_enabled,
        "run_active": state.platform_algo.run_active(),
        "max_symbols_per_run": max_symbols_per_run(),
        "active_bot_id": active_bot_id,
        "bots": summaries,
    })))
}

/// `GET /platform/algo/whoami` -- lightweight operator-access probe used by the
/// workstation shell to reveal the admin-only navigation entry.
pub async fn whoami(_admin: PlatformAdmin) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": true, "operator": true }))
}

fn secs_to_ns(sec: Option<i64>, fallback_ns: i64) -> i64 {
    sec.filter(|s| *s > 0)
        .map(|s| s.saturating_mul(1_000_000_000))
        .unwrap_or(fallback_ns)
}

fn closed_contract_symbol(c: &::market_data::deriv_trade::ClosedContract, fallback: &str) -> String {
    c.resolved_namespaced_symbol()
        .or_else(|| c.longcode.clone().filter(|s| !s.trim().is_empty()))
        .or_else(|| c.shortcode.clone().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| fallback.to_string())
}

fn open_contract_symbol(c: &::market_data::deriv_trade::OpenContract, fallback: &str) -> String {
    c.resolved_namespaced_symbol()
        .or_else(|| c.longcode.clone().filter(|s| !s.trim().is_empty()))
        .or_else(|| c.symbol.clone().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| fallback.to_string())
}

fn open_contract_matches_symbol(
    c: &::market_data::deriv_trade::OpenContract,
    symbol: &str,
) -> bool {
    if let Some(expected_code) = ::market_data::deriv::code_for_namespaced(symbol) {
        if let Some(code) = c.resolved_symbol_code() {
            return code.eq_ignore_ascii_case(expected_code);
        }
    }
    if let Some(ns) = c.resolved_namespaced_symbol() {
        if ns.eq_ignore_ascii_case(symbol) {
            return true;
        }
    }
    c.symbol
        .as_deref()
        .is_some_and(|raw| raw.eq_ignore_ascii_case(symbol))
}

/// Build the dashboard sections from the live Deriv account snapshot so the
/// platform panel matches the selected Deriv account (including contracts the
/// operator opened manually on the venue).
fn build_deriv_performance_overlay(
    snapshot: &DerivVenueSnapshot,
    bot: &db::platform_algo::PlatformAlgoBotRow,
    now_ns: i64,
    cached: bool,
    db_orders: &[db::platform_algo::PlatformOrderRow],
) -> serde_json::Value {
    let fallback_ns = snapshot.fetched_at_ns;
    let realized_pnl = snapshot.realized_pnl;
    let open_pnl = snapshot.open_pnl;
    let account_balance = snapshot.balance;
    let account_equity = snapshot.balance + snapshot.open_pnl;
    let starting_capital = snapshot.balance - realized_pnl;
    let starting_positive = if starting_capital > 0.0 {
        starting_capital
    } else {
        0.0
    };

    let mut sorted_closed = snapshot.closed_contracts.clone();
    sorted_closed.sort_by_key(|c| c.sell_time.or(c.purchase_time).unwrap_or(0));

    let mut closed_positions: Vec<serde_json::Value> = Vec::with_capacity(sorted_closed.len());
    let mut equity_curve: Vec<serde_json::Value> = Vec::with_capacity(sorted_closed.len());
    let mut daily: BTreeMap<String, (f64, usize, usize)> = BTreeMap::new();
    let mut symbols: BTreeMap<String, (usize, usize, f64, f64, f64)> = BTreeMap::new();
    let mut exit_reasons: BTreeMap<String, (usize, f64)> = BTreeMap::new();
    let mut closed_times: Vec<(i64, f64)> = Vec::with_capacity(sorted_closed.len());

    let mut cumulative = 0.0_f64;
    let mut peak_cumulative = 0.0_f64;
    let mut max_drawdown = 0.0_f64;
    let mut gross_profit = 0.0_f64;
    let mut gross_loss = 0.0_f64;
    let mut wins = 0usize;
    let mut losses = 0usize;
    let mut best_trade = f64::NEG_INFINITY;
    let mut worst_trade = f64::INFINITY;
    let mut win_run = 0i64;
    let mut loss_run = 0i64;
    let mut max_win_streak = 0i64;
    let mut max_loss_streak = 0i64;

    for c in &sorted_closed {
        let pnl = c.profit.unwrap_or(0.0);
        let symbol = closed_contract_symbol(c, &bot.venue);
        let side = match ::market_data::deriv_trade::contract_direction(c.contract_type.as_deref()) {
            Some("sell") => "short",
            _ => "long",
        };
        let opened_ns = secs_to_ns(c.purchase_time, fallback_ns);
        let closed_ns = secs_to_ns(c.sell_time.or(c.purchase_time), fallback_ns);
        let stake = c.buy_price.unwrap_or(0.0);
        let entry_price = c.entry_spot.unwrap_or(stake);
        let exit_price = c
            .exit_spot
            .or(c.sell_price)
            .unwrap_or(entry_price + pnl);

        if pnl > 0.0 {
            wins += 1;
            gross_profit += pnl;
            win_run += 1;
            loss_run = 0;
            max_win_streak = max_win_streak.max(win_run);
        } else if pnl < 0.0 {
            losses += 1;
            gross_loss += pnl.abs();
            loss_run += 1;
            win_run = 0;
            max_loss_streak = max_loss_streak.max(loss_run);
        } else {
            win_run = 0;
            loss_run = 0;
        }
        best_trade = best_trade.max(pnl);
        worst_trade = worst_trade.min(pnl);
        cumulative += pnl;
        peak_cumulative = peak_cumulative.max(cumulative);
        max_drawdown = max_drawdown.max(peak_cumulative - cumulative);
        closed_times.push((closed_ns, pnl));

        equity_curve.push(serde_json::json!({
            "closed_at": closed_ns,
            "symbol": symbol,
            "side": side,
            "pnl": pnl,
            "cumulative_pnl": cumulative,
            "equity": starting_capital + cumulative,
        }));

        let secs = closed_ns.div_euclid(1_000_000_000);
        let day = chrono::DateTime::from_timestamp(secs, 0)
            .map(|dt| dt.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let day_entry = daily.entry(day).or_insert((0.0, 0, 0));
        day_entry.0 += pnl;
        day_entry.1 += 1;
        if pnl > 0.0 {
            day_entry.2 += 1;
        }

        let sym_entry = symbols
            .entry(symbol.clone())
            .or_insert((0, 0, 0.0, 0.0, 0.0));
        sym_entry.0 += 1;
        if pnl > 0.0 {
            sym_entry.1 += 1;
            sym_entry.3 += pnl;
        } else if pnl < 0.0 {
            sym_entry.4 += pnl.abs();
        }
        sym_entry.2 += pnl;

        let reason = if pnl > 0.0 {
            "deriv_profit"
        } else if pnl < 0.0 {
            "deriv_loss"
        } else {
            "deriv_flat"
        };
        let reason_entry = exit_reasons.entry(reason.to_string()).or_insert((0, 0.0));
        reason_entry.0 += 1;
        reason_entry.1 += pnl;

        closed_positions.push(serde_json::json!({
            "id": c.contract_id.to_string(),
            "bot_id": bot.id,
            "symbol": symbol,
            "side": side,
            "status": "closed",
            "quantity": stake,
            "entry_price": entry_price,
            "stop_loss": null,
            "take_profit": null,
            "entry_fee": 0.0,
            "exit_price": exit_price,
            "exit_fee": 0.0,
            "realized_pnl": pnl,
            "exit_reason": reason,
            "opened_decision_id": null,
            "open_order_id": null,
            "close_order_id": null,
            "opened_at": opened_ns,
            "closed_at": closed_ns,
            "metadata": {
                "source": "deriv_venue",
                "contract_id": c.contract_id,
                "contract_type": c.contract_type,
                "buy_price": c.buy_price,
                "sell_price": c.sell_price,
                "payout": c.payout,
                "profit_percentage": c.profit_percentage,
                "currency": c.currency,
                "longcode": c.longcode,
            },
        }));
    }

    let closed_count = closed_positions.len();
    let win_rate_pct = if closed_count > 0 {
        wins as f64 / closed_count as f64 * 100.0
    } else {
        0.0
    };
    let avg_win = if wins > 0 {
        gross_profit / wins as f64
    } else {
        0.0
    };
    let avg_loss = if losses > 0 {
        gross_loss / losses as f64
    } else {
        0.0
    };
    let profit_factor = if gross_loss > 0.0 {
        Some(gross_profit / gross_loss)
    } else if gross_profit > 0.0 {
        None
    } else {
        Some(0.0)
    };
    let peak_equity = starting_capital + peak_cumulative;
    let max_drawdown_pct = if peak_equity > 0.0 {
        max_drawdown / peak_equity * 100.0
    } else {
        0.0
    };
    let current_streak = if win_run > 0 {
        win_run
    } else if loss_run > 0 {
        -loss_run
    } else {
        0
    };
    let return_pct = if starting_positive > 0.0 {
        realized_pnl / starting_positive * 100.0
    } else {
        0.0
    };
    let day_start_ns = utc_day_start_ns(now_ns);
    let sum_since = |since_ns: i64| -> f64 {
        closed_times
            .iter()
            .filter(|(ts, _)| *ts >= since_ns)
            .map(|(_, pnl)| *pnl)
            .sum()
    };
    let realized_today = sum_since(day_start_ns);
    let realized_7d = sum_since(now_ns - 7 * 86_400_000_000_000_i64);
    let realized_30d = sum_since(now_ns - 30 * 86_400_000_000_000_i64);

    let open_positions: Vec<serde_json::Value> = snapshot
        .open_contracts
        .iter()
        .map(|c| {
            let symbol = open_contract_symbol(c, &bot.venue);
            let side = match ::market_data::deriv_trade::contract_direction(c.contract_type.as_deref()) {
                Some("sell") => "short",
                _ => "long",
            };
            let stake = c.buy_price.unwrap_or(0.0);
            let entry_price = c.entry_spot.or(c.entry_tick).unwrap_or(0.0);
            let opened_ns = secs_to_ns(c.purchase_time.or(c.date_start), fallback_ns);
            let stop_loss = c
                .limit_order
                .as_ref()
                .and_then(|l| l.stop_loss.as_ref())
                .and_then(|l| l.order_amount.or(l.value));
            let take_profit = c
                .limit_order
                .as_ref()
                .and_then(|l| l.take_profit.as_ref())
                .and_then(|l| l.order_amount.or(l.value));
            serde_json::json!({
                "id": c.contract_id.to_string(),
                "bot_id": bot.id,
                "symbol": symbol,
                "side": side,
                "status": "open",
                "quantity": stake,
                "entry_price": entry_price,
                "stop_loss": stop_loss,
                "take_profit": take_profit,
                "entry_fee": 0.0,
                "exit_price": null,
                "exit_fee": 0.0,
                "realized_pnl": null,
                "unrealized_pnl": c.profit.unwrap_or(0.0),
                "exit_reason": null,
                "opened_decision_id": null,
                "open_order_id": null,
                "close_order_id": null,
                "opened_at": opened_ns,
                "closed_at": null,
                "metadata": {
                    "source": "deriv_venue",
                    "contract_id": c.contract_id,
                    "contract_type": c.contract_type,
                    "current_spot": c.current_spot,
                    "profit": c.profit,
                    "profit_percentage": c.profit_percentage,
                    "multiplier": c.multiplier,
                    "currency": c.currency,
                    "longcode": c.longcode,
                },
                "contract_id": c.contract_id,
                "profit": c.profit,
            })
        })
        .collect();
    let open_exposure: f64 = snapshot.open_stake;

    let daily_pnl: Vec<serde_json::Value> = daily
        .into_iter()
        .map(|(day, (pnl, trades, day_wins))| {
            serde_json::json!({
                "day": day,
                "pnl": pnl,
                "trades": trades,
                "wins": day_wins,
            })
        })
        .collect();

    let mut symbol_rows: Vec<serde_json::Value> = symbols
        .into_iter()
        .map(|(symbol, (trades, symbol_wins, pnl, gp, gl))| {
            let win_rate = if trades > 0 {
                symbol_wins as f64 / trades as f64 * 100.0
            } else {
                0.0
            };
            serde_json::json!({
                "symbol": symbol,
                "trades": trades,
                "wins": symbol_wins,
                "losses": trades.saturating_sub(symbol_wins),
                "win_rate_pct": win_rate,
                "pnl": pnl,
                "gross_profit": gp,
                "gross_loss": gl,
            })
        })
        .collect();
    symbol_rows.sort_by(|a, b| {
        b["pnl"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&a["pnl"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut exit_reason_rows: Vec<serde_json::Value> = exit_reasons
        .into_iter()
        .map(|(reason, (count, pnl))| {
            serde_json::json!({
                "reason": reason,
                "count": count,
                "pnl": pnl,
            })
        })
        .collect();
    exit_reason_rows.sort_by(|a, b| {
        b["count"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&a["count"].as_u64().unwrap_or(0))
    });

    // Merge venue contracts into orders so the orders table reflects everything
    // on the selected account, including trades opened outside the platform.
    let mut orders: Vec<serde_json::Value> = db_orders
        .iter()
        .map(|o| serde_json::to_value(o).unwrap_or(serde_json::json!({})))
        .collect();
    let known_contracts: HashSet<String> = db_orders
        .iter()
        .filter_map(|o| o.venue_order_id.clone())
        .filter(|id| !id.is_empty())
        .collect();
    let contracts = ::market_data::deriv_trade::contract_direction;
    for c in &snapshot.open_contracts {
        let id = c.contract_id.to_string();
        if known_contracts.contains(&id) {
            continue;
        }
        let symbol = open_contract_symbol(c, &bot.venue);
        let side = contracts(c.contract_type.as_deref()).unwrap_or("buy");
        let stake = c.buy_price.unwrap_or(0.0);
        let price = c.entry_spot.or(c.entry_tick).unwrap_or(stake);
        let opened_ns = secs_to_ns(c.purchase_time.or(c.date_start), fallback_ns);
        orders.push(serde_json::json!({
            "id": format!("deriv-open-{id}"),
            "bot_id": bot.id,
            "run_id": null,
            "decision_id": null,
            "client_order_id": format!("deriv-venue-open-{id}"),
            "symbol": symbol,
            "action": "entry",
            "side": side,
            "quantity": stake,
            "price": price,
            "notional": stake,
            "fee": 0.0,
            "status": "open",
            "reason": "deriv_open_contract",
            "metadata": {"source": "deriv_venue", "contract_id": id, "profit": c.profit},
            "created_at": opened_ns,
            "filled_at": opened_ns,
            "execution_mode": "live",
            "venue_order_id": id,
            "live_dry_run": false,
            "venue_response": {"source": "deriv_venue", "contract_id": id, "profit": c.profit},
        }));
    }
    for c in &sorted_closed {
        let id = c.contract_id.to_string();
        if known_contracts.contains(&id) {
            continue;
        }
        let symbol = closed_contract_symbol(c, &bot.venue);
        let stake = c.buy_price.unwrap_or(0.0);
        let filled_ns = secs_to_ns(c.sell_time.or(c.purchase_time), fallback_ns);
        let price = c
            .exit_spot
            .or(c.sell_price)
            .unwrap_or(stake + c.profit.unwrap_or(0.0));
        orders.push(serde_json::json!({
            "id": format!("deriv-closed-{id}"),
            "bot_id": bot.id,
            "run_id": null,
            "decision_id": null,
            "client_order_id": format!("deriv-venue-closed-{id}"),
            "symbol": symbol,
            "action": "exit",
            "side": match contracts(c.contract_type.as_deref()) {
                Some("sell") => "buy",
                _ => "sell",
            },
            "quantity": stake,
            "price": price,
            "notional": stake,
            "fee": 0.0,
            "status": "filled",
            "reason": "deriv_closed_contract",
            "metadata": {"source": "deriv_venue", "contract_id": id, "profit": c.profit},
            "created_at": filled_ns,
            "filled_at": filled_ns,
            "execution_mode": "live",
            "venue_order_id": id,
            "live_dry_run": false,
            "venue_response": {"source": "deriv_venue", "contract_id": id, "profit": c.profit, "sell_price": c.sell_price},
        }));
    }
    orders.sort_by(|a, b| {
        let ta = a["filled_at"].as_i64().or_else(|| a["created_at"].as_i64()).unwrap_or(0);
        let tb = b["filled_at"].as_i64().or_else(|| b["created_at"].as_i64()).unwrap_or(0);
        tb.cmp(&ta)
    });
    let mut order_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut order_mode: BTreeMap<String, usize> = BTreeMap::new();
    for order in &orders {
        let status = order["status"].as_str().unwrap_or("unknown").to_string();
        let mode = order["execution_mode"].as_str().unwrap_or("live").to_string();
        *order_status.entry(status).or_insert(0) += 1;
        *order_mode.entry(mode).or_insert(0) += 1;
    }
    let recent_orders: Vec<serde_json::Value> = orders.iter().take(100).cloned().collect();

    serde_json::json!({
        "kpis": {
            "capital": account_balance,
            "starting_capital": starting_capital,
            "equity": account_equity,
            "account_balance": account_balance,
            "account_equity": account_equity,
            "open_pnl": open_pnl,
            "realized_pnl": realized_pnl,
            "realized_pnl_today": realized_today,
            "realized_pnl_7d": realized_7d,
            "realized_pnl_30d": realized_30d,
            "return_pct": return_pct,
            "closed_trades": closed_count,
            "open_positions": open_positions.len(),
            "winning_trades": wins,
            "losing_trades": losses,
            "win_rate_pct": win_rate_pct,
            "gross_profit": gross_profit,
            "gross_loss": gross_loss,
            "profit_factor": profit_factor,
            "avg_win": avg_win,
            "avg_loss": avg_loss,
            "expectancy": if closed_count > 0 { realized_pnl / closed_count as f64 } else { 0.0 },
            "best_trade": if closed_count > 0 { best_trade } else { 0.0 },
            "worst_trade": if closed_count > 0 { worst_trade } else { 0.0 },
            "max_drawdown": max_drawdown,
            "max_drawdown_pct": max_drawdown_pct,
            "current_streak": current_streak,
            "max_win_streak": max_win_streak,
            "max_loss_streak": max_loss_streak,
            "fees_paid": 0.0,
            "open_exposure": open_exposure,
        },
        "equity_curve": equity_curve,
        "daily_pnl": daily_pnl,
        "symbol_performance": symbol_rows,
        "exit_reasons": exit_reason_rows,
        "open_positions": open_positions,
        "closed_positions": closed_positions.iter().rev().take(100).cloned().collect::<Vec<_>>(),
        "orders": {
            "sampled": orders.len(),
            "by_status": order_status,
            "by_mode": order_mode,
            "recent": recent_orders,
        },
        "account_sync": {
            "ok": true,
            "source": "deriv_account",
            "account_id": snapshot.account_id,
            "environment": snapshot.environment,
            "currency": snapshot.currency,
            "balance": account_balance,
            "equity": account_equity,
            "open_pnl": open_pnl,
            "open_stake": snapshot.open_stake,
            "realized_pnl": realized_pnl,
            "open_contracts": snapshot.open_contracts.len(),
            "closed_contracts": snapshot.closed_contracts.len(),
            "fetched_at_ns": snapshot.fetched_at_ns,
            "age_ns": now_ns.saturating_sub(snapshot.fetched_at_ns),
            "cached": cached,
            "warnings": snapshot.warnings,
        },
    })
}

/// `GET /platform/algo/performance` -- operator-only performance dashboard
/// payload: bot state, PnL/risk KPIs, equity curve, daily/symbol breakdowns,
/// positions, decision mix, slave health and recent runs/orders.
pub async fn performance(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(q): ApiQuery<SummaryQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let pool = database.pool();
    let bot = resolve_bot(&database, q.bot_id, q.venue.as_deref()).await?;
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let decision_limit = clamp_limit(q.limit, 200);

    let latest_run = db::platform_algo::list_runs(pool, bot.id, 1)
        .await
        .map_err(|e| ApiError::internal(format!("list runs failed: {e}")))?
        .into_iter()
        .next();
    let runs = db::platform_algo::list_runs(pool, bot.id, 500)
        .await
        .map_err(|e| ApiError::internal(format!("list runs failed: {e}")))?;
    let decisions = db::platform_algo::list_decisions(pool, bot.id, None, decision_limit)
        .await
        .map_err(|e| ApiError::internal(format!("list decisions failed: {e}")))?;
    let slaves = db::platform_algo::slave_health(pool, bot.id)
        .await
        .map_err(|e| ApiError::internal(format!("slave health failed: {e}")))?;
    let open_positions = db::platform_algo::list_open_positions(pool, bot.id)
        .await
        .map_err(|e| ApiError::internal(format!("list open positions failed: {e}")))?;
    let closed_positions = db::platform_algo::list_closed_positions(pool, bot.id, 5000)
        .await
        .map_err(|e| ApiError::internal(format!("list closed positions failed: {e}")))?;
    let orders = db::platform_algo::list_orders(pool, bot.id, 1000)
        .await
        .map_err(|e| ApiError::internal(format!("list orders failed: {e}")))?;

    let realized_pnl = db::platform_algo::realized_pnl_total(pool, bot.id)
        .await
        .unwrap_or(0.0);
    let realized_today =
        db::platform_algo::realized_pnl_since(pool, bot.id, utc_day_start_ns(now_ns))
            .await
            .unwrap_or(0.0);
    let realized_7d =
        db::platform_algo::realized_pnl_since(pool, bot.id, now_ns - 7 * 86_400_000_000_000_i64)
            .await
            .unwrap_or(0.0);
    let realized_30d =
        db::platform_algo::realized_pnl_since(pool, bot.id, now_ns - 30 * 86_400_000_000_000_i64)
            .await
            .unwrap_or(0.0);

    let mut equity_curve = Vec::with_capacity(closed_positions.len());
    let mut daily: std::collections::BTreeMap<String, (f64, usize, usize)> =
        std::collections::BTreeMap::new();
    // symbol -> (trades, wins, pnl, gross_profit, gross_loss)
    let mut symbols: std::collections::BTreeMap<String, (usize, usize, f64, f64, f64)> =
        std::collections::BTreeMap::new();
    // reason -> (count, pnl)
    let mut exit_reasons: std::collections::BTreeMap<String, (usize, f64)> =
        std::collections::BTreeMap::new();

    let mut cumulative = 0.0_f64;
    let mut peak_cumulative = 0.0_f64;
    let mut max_drawdown = 0.0_f64;
    let mut gross_profit = 0.0_f64;
    let mut gross_loss = 0.0_f64;
    let mut wins = 0usize;
    let mut losses = 0usize;
    let mut fees_paid = 0.0_f64;
    let mut best_trade = f64::NEG_INFINITY;
    let mut worst_trade = f64::INFINITY;
    let mut win_run = 0i64;
    let mut loss_run = 0i64;
    let mut max_win_streak = 0i64;
    let mut max_loss_streak = 0i64;

    for row in &closed_positions {
        let pnl = row.realized_pnl.unwrap_or(0.0);
        let closed_at = row.closed_at.unwrap_or(row.opened_at);
        fees_paid += row.entry_fee + row.exit_fee;
        if pnl > 0.0 {
            wins += 1;
            gross_profit += pnl;
            win_run += 1;
            loss_run = 0;
            max_win_streak = max_win_streak.max(win_run);
        } else if pnl < 0.0 {
            losses += 1;
            gross_loss += pnl.abs();
            loss_run += 1;
            win_run = 0;
            max_loss_streak = max_loss_streak.max(loss_run);
        } else {
            win_run = 0;
            loss_run = 0;
        }
        best_trade = best_trade.max(pnl);
        worst_trade = worst_trade.min(pnl);
        cumulative += pnl;
        peak_cumulative = peak_cumulative.max(cumulative);
        max_drawdown = max_drawdown.max(peak_cumulative - cumulative);

        equity_curve.push(serde_json::json!({
            "closed_at": closed_at,
            "symbol": row.symbol,
            "side": row.side,
            "pnl": pnl,
            "cumulative_pnl": cumulative,
            "equity": bot.capital + cumulative,
        }));

        let secs = closed_at.div_euclid(1_000_000_000);
        let day = chrono::DateTime::from_timestamp(secs, 0)
            .map(|dt| dt.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let day_entry = daily.entry(day).or_insert((0.0, 0, 0));
        day_entry.0 += pnl;
        day_entry.1 += 1;
        if pnl > 0.0 {
            day_entry.2 += 1;
        }

        let sym_entry = symbols
            .entry(row.symbol.clone())
            .or_insert((0, 0, 0.0, 0.0, 0.0));
        sym_entry.0 += 1;
        if pnl > 0.0 {
            sym_entry.1 += 1;
            sym_entry.3 += pnl;
        } else if pnl < 0.0 {
            sym_entry.4 += pnl.abs();
        }
        sym_entry.2 += pnl;

        let reason = row
            .exit_reason
            .clone()
            .unwrap_or_else(|| "unknown".to_string());
        let reason_entry = exit_reasons.entry(reason).or_insert((0, 0.0));
        reason_entry.0 += 1;
        reason_entry.1 += pnl;
    }

    let closed_count = closed_positions.len();
    let win_rate_pct = if closed_count > 0 {
        wins as f64 / closed_count as f64 * 100.0
    } else {
        0.0
    };
    let avg_win = if wins > 0 {
        gross_profit / wins as f64
    } else {
        0.0
    };
    let avg_loss = if losses > 0 {
        gross_loss / losses as f64
    } else {
        0.0
    };
    let profit_factor = if gross_loss > 0.0 {
        Some(gross_profit / gross_loss)
    } else if gross_profit > 0.0 {
        None
    } else {
        Some(0.0)
    };
    let peak_equity = bot.capital + peak_cumulative;
    let max_drawdown_pct = if peak_equity > 0.0 {
        max_drawdown / peak_equity * 100.0
    } else {
        0.0
    };
    let current_streak = if win_run > 0 {
        win_run
    } else if loss_run > 0 {
        -loss_run
    } else {
        0
    };
    let return_pct = if bot.capital > 0.0 {
        realized_pnl / bot.capital * 100.0
    } else {
        0.0
    };
    let open_exposure: f64 = open_positions
        .iter()
        .map(|p| p.quantity * p.entry_price)
        .sum();

    let daily_pnl: Vec<serde_json::Value> = daily
        .into_iter()
        .map(|(day, (pnl, trades, day_wins))| {
            serde_json::json!({
                "day": day,
                "pnl": pnl,
                "trades": trades,
                "wins": day_wins,
            })
        })
        .collect();

    let mut symbol_rows: Vec<serde_json::Value> = symbols
        .into_iter()
        .map(|(symbol, (trades, symbol_wins, pnl, gp, gl))| {
            let win_rate = if trades > 0 {
                symbol_wins as f64 / trades as f64 * 100.0
            } else {
                0.0
            };
            serde_json::json!({
                "symbol": symbol,
                "trades": trades,
                "wins": symbol_wins,
                "losses": trades.saturating_sub(symbol_wins),
                "win_rate_pct": win_rate,
                "pnl": pnl,
                "gross_profit": gp,
                "gross_loss": gl,
            })
        })
        .collect();
    symbol_rows.sort_by(|a, b| {
        b["pnl"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&a["pnl"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut exit_reason_rows: Vec<serde_json::Value> = exit_reasons
        .into_iter()
        .map(|(reason, (count, pnl))| {
            serde_json::json!({
                "reason": reason,
                "count": count,
                "pnl": pnl,
            })
        })
        .collect();
    exit_reason_rows.sort_by(|a, b| {
        b["count"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&a["count"].as_u64().unwrap_or(0))
    });

    let mut decision_breakdown: std::collections::BTreeMap<String, i64> =
        std::collections::BTreeMap::new();
    let mut reason_breakdown: std::collections::BTreeMap<String, i64> =
        std::collections::BTreeMap::new();
    for row in &decisions {
        *decision_breakdown.entry(row.decision.clone()).or_insert(0) += 1;
        let reason = reason_code(&row.decision, &row.explanation, &row.disagreements);
        *reason_breakdown
            .entry(format!("{}:{reason}", row.decision))
            .or_insert(0) += 1;
    }

    let mut run_ok = 0usize;
    let mut run_error = 0usize;
    let mut run_running = 0usize;
    let mut duration_sum_ms = 0.0_f64;
    let mut duration_count = 0usize;
    for run in &runs {
        match run.status.as_str() {
            "ok" => run_ok += 1,
            "error" => run_error += 1,
            "running" => run_running += 1,
            _ => {}
        }
        if let Some(finished) = run.finished_at {
            if finished >= run.started_at {
                duration_sum_ms += (finished - run.started_at) as f64 / 1_000_000.0;
                duration_count += 1;
            }
        }
    }
    let avg_run_duration_ms = if duration_count > 0 {
        Some(duration_sum_ms / duration_count as f64)
    } else {
        None
    };

    let mut order_status: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut order_mode: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for order in &orders {
        *order_status.entry(order.status.clone()).or_insert(0) += 1;
        *order_mode.entry(order.execution_mode.clone()).or_insert(0) += 1;
    }

    let scheduler_enabled =
        std::env::var("PLATFORM_ALGO_ENABLED").ok().as_deref() == Some("true");
    let live_dry_run = std::env::var("PLATFORM_ALGO_LIVE_DRY_RUN")
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "0" | "no"))
        .unwrap_or(true);
    let active_bot_id = db::platform_algo::active_bot_id(pool).await.ok().flatten();

    let mut response = serde_json::json!({
        "ok": true,
        "generated_at_ns": now_ns,
        "scheduler_enabled": scheduler_enabled,
        "run_active": state.platform_algo.run_active(),
        "live_dry_run": live_dry_run,
        "active_bot_id": active_bot_id,
        "bot": bot,
        "latest_run": latest_run,
        "kpis": {
            "capital": bot.capital,
            "realized_pnl": realized_pnl,
            "realized_pnl_today": realized_today,
            "realized_pnl_7d": realized_7d,
            "realized_pnl_30d": realized_30d,
            "return_pct": return_pct,
            "closed_trades": closed_count,
            "open_positions": open_positions.len(),
            "winning_trades": wins,
            "losing_trades": losses,
            "win_rate_pct": win_rate_pct,
            "gross_profit": gross_profit,
            "gross_loss": gross_loss,
            "profit_factor": profit_factor,
            "avg_win": avg_win,
            "avg_loss": avg_loss,
            "expectancy": if closed_count > 0 { realized_pnl / closed_count as f64 } else { 0.0 },
            "best_trade": if closed_count > 0 { best_trade } else { 0.0 },
            "worst_trade": if closed_count > 0 { worst_trade } else { 0.0 },
            "max_drawdown": max_drawdown,
            "max_drawdown_pct": max_drawdown_pct,
            "current_streak": current_streak,
            "max_win_streak": max_win_streak,
            "max_loss_streak": max_loss_streak,
            "fees_paid": fees_paid,
            "open_exposure": open_exposure,
        },
        "equity_curve": equity_curve,
        "daily_pnl": daily_pnl,
        "symbol_performance": symbol_rows,
        "exit_reasons": exit_reason_rows,
        "open_positions": open_positions,
        "closed_positions": closed_positions.iter().rev().take(100).collect::<Vec<_>>(),
        "decisions": {
            "sampled": decisions.len(),
            "decision_breakdown": decision_breakdown,
            "reason_breakdown": reason_breakdown,
            "recent": decisions,
        },
        "slaves": slaves,
        "orders": {
            "sampled": orders.len(),
            "by_status": order_status,
            "by_mode": order_mode,
            "recent": orders.iter().take(100).collect::<Vec<_>>(),
        },
        "runs": {
            "sampled": runs.len(),
            "ok": run_ok,
            "error": run_error,
            "running": run_running,
            "avg_duration_ms": avg_run_duration_ms,
            "recent": runs.iter().take(30).collect::<Vec<_>>(),
        },
    });

    if bot.venue.eq_ignore_ascii_case("deriv") {
        match fetch_deriv_snapshot(&state, &bot, false).await {
            Ok((snapshot, cached)) => {
                let overlay = build_deriv_performance_overlay(&snapshot, &bot, now_ns, cached, &orders);
                if let Some(obj) = response.as_object_mut() {
                    for key in [
                        "kpis",
                        "equity_curve",
                        "daily_pnl",
                        "symbol_performance",
                        "exit_reasons",
                        "open_positions",
                        "closed_positions",
                        "orders",
                        "account_sync",
                    ] {
                        if let Some(value) = overlay.get(key) {
                            obj.insert(key.to_string(), value.clone());
                        }
                    }
                }
            }
            Err(error) => {
                if let Some(obj) = response.as_object_mut() {
                    obj.insert(
                        "account_sync".to_string(),
                        serde_json::json!({
                            "ok": false,
                            "source": "deriv_account",
                            "error": error,
                            "selected_account_id": bot.deriv_account_id,
                            "selected_environment": bot.deriv_environment,
                        }),
                    );
                }
            }
        }
    }

    Ok(Json(response))
}

/// Request body for `POST /platform/algo/active-bot`.
#[derive(Debug, Deserialize)]
pub struct SetActiveBotRequest {
    /// Bot the operator wants to watch and auto-trade.
    pub bot_id: Option<uuid::Uuid>,
    /// Venue fallback when `bot_id` is omitted.
    pub venue: Option<String>,
}

/// `POST /platform/algo/active-bot` -- persist which platform bot is watched
/// and auto-traded by the scheduler. The scheduler runs this bot's venue,
/// symbol universe, ladder, cadence and Deriv account binding.
pub async fn set_active_bot(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<SetActiveBotRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    let saved = db::platform_algo::set_active_bot(database.pool(), Some(bot.id))
        .await
        .map_err(|e| ApiError::internal(format!("set active bot failed: {e}")))?;
    let _ = db::platform_algo::record_operator_action(
        database.pool(),
        Some(bot.id),
        "platform-admin",
        "set_active_bot",
        serde_json::json!({
            "venue": bot.venue,
            "name": bot.name,
            "deriv_account_id": bot.deriv_account_id,
            "deriv_environment": bot.deriv_environment,
        }),
    )
    .await;
    tracing::info!(
        bot_id = %bot.id,
        venue = %bot.venue,
        "platform algo active watch/auto-trade bot updated"
    );
    notify_platform_algo_telegram(format!(
        "Platform algo watch/auto-trade bot\nactive={} ({})\nvenue={} mode={} status={}\nderiv={} {}",
        bot.name,
        bot.id,
        bot.venue,
        bot.mode,
        bot.status,
        bot.deriv_account_id.clone().unwrap_or_else(|| "-".to_string()),
        bot.deriv_environment.clone().unwrap_or_else(|| "-".to_string()).to_uppercase(),
    ));
    Ok(Json(serde_json::json!({
        "ok": true,
        "active_bot_id": saved,
        "bot": bot,
    })))
}

/// `GET /platform/algo/config` -- resolved bot configuration.
pub async fn get_config(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(q): ApiQuery<BotQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, q.bot_id, q.venue.as_deref()).await?;
    Ok(Json(serde_json::json!({ "ok": true, "bot": bot })))
}

/// `GET /platform/algo/deriv/accounts` -- list the Deriv accounts visible to
/// the configured platform PAT, plus the bot's current selection. Never
/// returns the PAT itself.
pub async fn get_deriv_accounts(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(q): ApiQuery<BotQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, q.bot_id, q.venue.as_deref()).await?;
    let pat = match platform_deriv_pat() {
        Some(pat) => pat,
        None => {
            return Ok(Json(serde_json::json!({
                "ok": true,
                "configured": false,
                "message": "Set PLATFORM_ALGO_DERIV_PAT on the server to list Deriv accounts.",
                "accounts": [],
                "selected_account_id": bot.deriv_account_id,
                "selected_environment": bot.deriv_environment,
            })));
        }
    };
    let discovered = ::market_data::deriv::DerivClient::from_env()
        .accounts(&pat)
        .await
        .map_err(|e| {
            ApiError::bad_request(
                "DERIV_ACCOUNTS_DISCOVERY_FAILED",
                format!("could not list accounts for the configured Deriv PAT: {e}"),
            )
        })?;
    let accounts: Vec<serde_json::Value> = discovered
        .iter()
        .map(|a| {
            let environment = if a.is_demo() { "demo" } else { "real" };
            serde_json::json!({
                "account_id": a.account_id,
                "currency": a.currency,
                "environment": environment,
                "is_demo": a.is_demo(),
                "balance": a.balance,
                "status": a.status,
                "group": a.group,
            })
        })
        .collect();
    Ok(Json(serde_json::json!({
        "ok": true,
        "configured": true,
        "accounts": accounts,
        "selected_account_id": bot.deriv_account_id,
        "selected_environment": bot.deriv_environment,
    })))
}

/// `GET /platform/algo/deriv/symbols` -- list Deriv symbols the platform can
/// trade/analyze (namespaced) so the UI can offer selection and auto-pick.
pub async fn get_deriv_symbols(
    State(_state): State<AppState>,
    _admin: PlatformAdmin,
) -> Result<Json<serde_json::Value>, ApiError> {
    let symbols: Vec<serde_json::Value> = ::market_data::deriv::DERIV_INSTRUMENTS
        .iter()
        .map(|i| {
            let namespaced = ::market_data::deriv::namespaced_symbol_for(i.code)
                .unwrap_or_else(|| format!("DERIV:{}", i.symbol));
            serde_json::json!({
                "symbol": namespaced,
                "name": i.symbol,
                "code": i.code,
                "product": i.product,
            })
        })
        .collect();
    Ok(Json(serde_json::json!({
        "ok": true,
        "symbols": symbols,
        "defaults": default_deriv_symbols(),
    })))
}

/// Request body for `PUT /platform/algo/config`.
#[derive(Debug, Deserialize)]
pub struct UpdateConfigRequest {
    /// Opt in to Alchemist setup votes for paper bots.
    pub alchemist_vote_enabled: Option<bool>,
    /// Opt in to APA setup votes for paper bots.
    pub apa_vote_enabled: Option<bool>,
    /// Opt in to Flipping Markets setup votes for paper bots.
    pub flipping_markets_vote_enabled: Option<bool>,
    /// Enable pretrained Kronos votes for paper bots.
    pub kronos_vote_enabled: Option<bool>,
    /// Opt in to preliminary neural votes for paper bots only.
    pub neural_vote_enabled: Option<bool>,
    /// Explicit bot id.
    pub bot_id: Option<uuid::Uuid>,
    /// Venue fallback when `bot_id` is omitted.
    pub venue: Option<String>,
    /// Replacement symbol universe.
    pub symbols: Option<Vec<String>>,
    /// Replacement ladder (comma-separated, coarsest -> finest).
    pub ladder: Option<String>,
    /// Cadence seconds (>= 60).
    pub cadence_sec: Option<i64>,
    /// Paper capital (> 0).
    pub capital: Option<f64>,
    /// Max daily loss percent (0..=100].
    pub max_daily_loss_pct: Option<f64>,
    /// Max position percent (0..=100].
    pub max_position_pct: Option<f64>,
    /// Max open positions (>= 1).
    pub max_open_positions: Option<i64>,
    /// Symbol cooldown seconds (>= 0).
    pub symbol_cooldown_sec: Option<i64>,
    /// Connected broker account UUID (Deriv connection row) for platform automation.
    /// Empty string clears it.
    pub broker_account_ref: Option<String>,
    /// Selected Deriv options account id (from `GET /platform/algo/deriv/accounts`).
    /// Empty string clears the explicit selection (auto-pick demo).
    pub deriv_account_id: Option<String>,
    /// Selected Deriv environment: `demo` or `real`.
    pub deriv_environment: Option<String>,
    /// Explicit confirmation required when saving a `real` Deriv account.
    pub confirm_real: Option<bool>,
}

/// `PUT /platform/algo/config` -- update the watchlist, ladder, cadence, capital
/// or risk limits for a platform bot. Validation is fail-closed: invalid values
/// return 400 and nothing is written.
pub async fn update_config(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<UpdateConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;

    let symbol_universe = match req.symbols {
        Some(raw) => {
            let mut seen = HashSet::new();
            let symbols: Vec<String> = raw
                .into_iter()
                .map(|s| s.trim().to_uppercase())
                .filter(|s| !s.is_empty() && seen.insert(s.clone()))
                .collect();
            if symbols.is_empty() {
                return Err(ApiError::bad_request(
                    "INVALID_SYMBOLS",
                    "symbols must contain at least one symbol",
                ));
            }
            Some(serde_json::json!(symbols))
        }
        None => None,
    };
    let ladder = match req.ladder {
        Some(raw) => {
            let parsed = parse_ladder(&raw)?;
            Some(serde_json::json!(parsed
                .iter()
                .map(|tf| timeframe_label(*tf))
                .collect::<Vec<_>>()))
        }
        None => None,
    };
    let cadence_sec = match req.cadence_sec {
        Some(v) if (60..=86_400).contains(&v) => Some(v as i32),
        Some(_) => {
            return Err(ApiError::bad_request(
                "INVALID_CADENCE",
                "cadence_sec must be between 60 and 86400",
            ))
        }
        None => None,
    };
    let capital = match req.capital {
        Some(v) if v.is_finite() && v > 0.0 => Some(v),
        Some(_) => {
            return Err(ApiError::bad_request(
                "INVALID_CAPITAL",
                "capital must be a finite positive number",
            ))
        }
        None => None,
    };
    let max_daily_loss_pct = match req.max_daily_loss_pct {
        Some(v) if v.is_finite() && v > 0.0 && v <= 100.0 => Some(v),
        Some(_) => {
            return Err(ApiError::bad_request(
                "INVALID_RISK_LIMIT",
                "max_daily_loss_pct must be in (0, 100]",
            ))
        }
        None => None,
    };
    let max_position_pct = match req.max_position_pct {
        Some(v) if v.is_finite() && v > 0.0 && v <= 100.0 => Some(v),
        Some(_) => {
            return Err(ApiError::bad_request(
                "INVALID_RISK_LIMIT",
                "max_position_pct must be in (0, 100]",
            ))
        }
        None => None,
    };
    let max_open_positions = match req.max_open_positions {
        Some(v) if (1..=100).contains(&v) => Some(v as i32),
        Some(_) => {
            return Err(ApiError::bad_request(
                "INVALID_RISK_LIMIT",
                "max_open_positions must be between 1 and 100",
            ))
        }
        None => None,
    };
    let symbol_cooldown_sec = match req.symbol_cooldown_sec {
        Some(v) if (0..=2_592_000).contains(&v) => Some(v as i32),
        Some(_) => {
            return Err(ApiError::bad_request(
                "INVALID_RISK_LIMIT",
                "symbol_cooldown_sec must be between 0 and 2592000",
            ))
        }
        None => None,
    };

    let slaves = if req.neural_vote_enabled.is_some() || req.kronos_vote_enabled.is_some() || req.alchemist_vote_enabled.is_some() || req.apa_vote_enabled.is_some() || req.flipping_markets_vote_enabled.is_some() {
        if req.apa_vote_enabled == Some(true) && bot.mode != "paper" {
            return Err(ApiError::bad_request("APA_VOTE_DISABLED", "APA voting requires a paper bot"));
        }
        if req.alchemist_vote_enabled == Some(true) && bot.mode != "paper" {
            return Err(ApiError::bad_request("ALCHEMIST_VOTE_DISABLED", "Alchemist voting requires a paper bot"));
        }
        if req.flipping_markets_vote_enabled == Some(true) && bot.mode != "paper" {
            return Err(ApiError::bad_request("FLIPPING_MARKETS_VOTE_DISABLED", "Flipping Markets voting requires a paper bot"));
        }
        if req.neural_vote_enabled == Some(true) && (bot.mode != "paper" || !crate::platform_neural::configured()) {
            return Err(ApiError::bad_request("NEURAL_VOTE_DISABLED", "neural voting requires a configured worker and a paper bot"));
        }
        if req.kronos_vote_enabled == Some(true) && bot.mode != "paper" {
            return Err(ApiError::bad_request("KRONOS_VOTE_DISABLED", "Kronos voting requires a paper bot"));
        }
        let mut specs = config_from_row(&bot, symbols_from_json(&bot.symbol_universe).unwrap_or_default()).slaves;
        for (id, enabled) in [("neural_research", req.neural_vote_enabled), ("kronos", req.kronos_vote_enabled), ("alchemist_msnr", req.alchemist_vote_enabled), ("apa_trading_physiology", req.apa_vote_enabled), ("flipping_markets", req.flipping_markets_vote_enabled)] {
            if let (Some(spec), Some(enabled)) = (specs.iter_mut().find(|s| s.id == id), enabled) {
                spec.vote_eligible = enabled;
                if enabled { spec.enabled = true; }
            }
        }
        Some(serde_json::to_value(specs).map_err(|e| ApiError::internal(format!("serialize slaves: {e}")))?)
    } else { None };
    let broker_account_ref = req.broker_account_ref.as_ref().map(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() { None } else { Some(trimmed.to_string()) }
    });
    if let Some(Some(ref id)) = broker_account_ref {
        uuid::Uuid::parse_str(id).map_err(|_| {
            ApiError::bad_request("INVALID_BROKER_ACCOUNT_REF", "broker_account_ref must be a UUID")
        })?;
    }

    // Deriv account selection: demo/real must be chosen explicitly from the
    // PAT's discovered account list. Real requires `confirm_real: true`.
    let mut deriv_account_id: Option<Option<String>> = None;
    let mut deriv_environment: Option<Option<String>> = None;
    let mut selected_deriv: Option<(String, String)> = None;
    if let Some(raw_account) = req.deriv_account_id.as_ref() {
        let account = raw_account.trim();
        if account.is_empty() {
            deriv_account_id = Some(None);
            deriv_environment = Some(None);
        } else {
            let env_raw = req.deriv_environment.as_deref().unwrap_or("").trim().to_ascii_lowercase();
            if env_raw != "demo" && env_raw != "real" {
                return Err(ApiError::bad_request(
                    "INVALID_DERIV_ENVIRONMENT",
                    "deriv_environment must be 'demo' or 'real'",
                ));
            }
            let pat = platform_deriv_pat().ok_or_else(|| {
                ApiError::bad_request(
                    "DERIV_PAT_NOT_CONFIGURED",
                    "PLATFORM_ALGO_DERIV_PAT is not set on the server; set the PAT env key first",
                )
            })?;
            let discovered = ::market_data::deriv::DerivClient::from_env()
                .accounts(&pat)
                .await
                .map_err(|e| {
                    ApiError::bad_request(
                        "DERIV_ACCOUNTS_DISCOVERY_FAILED",
                        format!("could not list accounts for the configured Deriv PAT: {e}"),
                    )
                })?;
            let chosen = discovered.iter().find(|a| a.account_id == account).ok_or_else(|| {
                ApiError::bad_request(
                    "DERIV_ACCOUNT_NOT_FOUND",
                    format!("Deriv account {account} is not visible to the configured PAT"),
                )
            })?;
            let discovered_env = if chosen.is_demo() { "demo" } else { "real" };
            if env_raw != discovered_env {
                return Err(ApiError::bad_request(
                    "DERIV_ENVIRONMENT_MISMATCH",
                    format!(
                        "Deriv account {account} is a {discovered_env} account, not {env_raw}"
                    ),
                ));
            }
            if discovered_env == "real" && req.confirm_real != Some(true) {
                return Err(ApiError::bad_request(
                    "REAL_ACCOUNT_CONFIRMATION_REQUIRED",
                    "saving a real Deriv account requires confirm_real: true",
                ));
            }
            selected_deriv = Some((chosen.account_id.clone(), discovered_env.to_string()));
            deriv_account_id = Some(Some(chosen.account_id.clone()));
            deriv_environment = Some(Some(discovered_env.to_string()));
        }
    } else if req.deriv_environment.is_some() {
        return Err(ApiError::bad_request(
            "DERIV_ACCOUNT_REQUIRED",
            "deriv_account_id is required when setting deriv_environment",
        ));
    }

    // Binding a Deriv account to a non-Deriv bot creates (or reuses) the
    // dedicated venue=deriv bot so execution and dashboard sync actually run
    // against the selected Deriv account instead of the Binance paper ledger.
    let mut target_bot = bot.clone();
    let mut created_deriv_bot = false;
    if let Some((ref account, ref environment)) = selected_deriv {
        if !bot.venue.eq_ignore_ascii_case("deriv") {
            target_bot = match db::platform_algo::find_bot_by_name(
                database.pool(),
                PLATFORM_BOT_NAME,
                "deriv",
            )
            .await
            .map_err(|e| ApiError::internal(format!("find Deriv bot failed: {e}")))?
            {
                Some(existing) => existing,
                None => {
                    let deriv_symbols = {
                        let defaults = default_deriv_symbols();
                        if defaults.is_empty() {
                            vec!["DERIV:R_75".to_string()]
                        } else {
                            defaults
                        }
                    };
                    let base_cfg = PlatformBotConfig::paper_v1(
                        PLATFORM_BOT_NAME,
                        "deriv",
                        deriv_symbols.clone(),
                    );
                    let ladder_json = if parse_ladder(&ladder_from_json(&bot.ladder).unwrap_or_default()).is_ok() {
                        bot.ladder.clone()
                    } else {
                        serde_json::to_value(
                            base_cfg.ladder.iter().map(|s| s.to_ascii_lowercase()).collect::<Vec<_>>(),
                        )
                        .unwrap_or(serde_json::json!(["4h", "1h", "15m", "5m"]))
                    };
                    let created = db::platform_algo::create_bot(
                        database.pool(),
                        &db::platform_algo::NewPlatformAlgoBot {
                            name: PLATFORM_BOT_NAME.to_string(),
                            mode: "live".to_string(),
                            venue: "deriv".to_string(),
                            status: "active".to_string(),
                            symbol_universe: serde_json::json!(deriv_symbols),
                            ladder: ladder_json,
                            cadence_sec: 300,
                            capital: if bot.capital > 0.0 { bot.capital } else { env_paper_capital() },
                            max_daily_loss_pct: bot.max_daily_loss_pct,
                            max_position_pct: bot.max_position_pct,
                            max_open_positions: bot.max_open_positions,
                            symbol_cooldown_sec: bot.symbol_cooldown_sec,
                            kill_switch: false,
                            broker_account_ref: bot.broker_account_ref.clone(),
                            deriv_account_id: Some(account.clone()),
                            deriv_environment: Some(environment.clone()),
                            slaves: serde_json::to_value(&base_cfg.slaves)
                                .unwrap_or(serde_json::json!([])),
                        },
                    )
                    .await
                    .map_err(|e| ApiError::internal(format!("create Deriv bot failed: {e}")))?;
                    created_deriv_bot = true;
                    created
                }
            };
        }
    }

    let update = db::platform_algo::PlatformBotConfigUpdate {
        slaves,
        symbol_universe,
        ladder,
        cadence_sec,
        capital,
        max_daily_loss_pct,
        max_position_pct,
        max_open_positions,
        symbol_cooldown_sec,
        broker_account_ref,
        deriv_account_id,
        deriv_environment,
    };
    let updated = db::platform_algo::update_bot_config(database.pool(), target_bot.id, &update)
        .await
        .map_err(|e| ApiError::internal(format!("update config failed: {e}")))?
        .ok_or_else(|| ApiError::not_found(format!("platform bot {} not found", target_bot.id)))?;

    let mut active_bot_id: Option<uuid::Uuid> = None;
    if let Some((ref account, ref environment)) = selected_deriv {
        // The selected Deriv account is the one being watched/auto-traded;
        // persist that binding so the scheduler runs this bot after restarts.
        active_bot_id = db::platform_algo::set_active_bot(database.pool(), Some(updated.id))
            .await
            .map_err(|e| ApiError::internal(format!("set active bot failed: {e}")))?;
        let _ = db::platform_algo::record_operator_action(
            database.pool(),
            Some(updated.id),
            "platform-admin",
            "select_deriv_account",
            serde_json::json!({
                "account_id": account,
                "environment": environment,
                "source_bot_id": bot.id,
                "bound_bot_id": updated.id,
                "created_deriv_bot": created_deriv_bot,
            }),
        )
        .await;
        let symbol_count = symbols_from_json(&updated.symbol_universe).unwrap_or_default().len();
        notify_platform_algo_telegram(format!(
            "Platform algo config\nActive Deriv bot bound\nbot={} ({})\naccount={} {}\nsymbols={} · cadence={}s\nmode={} status={} kill_switch={}",
            updated.name,
            updated.id,
            account,
            environment.to_uppercase(),
            symbol_count,
            updated.cadence_sec,
            updated.mode,
            updated.status,
            updated.kill_switch,
        ));
    }

    Ok(Json(serde_json::json!({
        "ok": true,
        "bot": updated,
        "active_bot_id": active_bot_id,
        "bound_venue": updated.venue,
        "created_deriv_bot": created_deriv_bot,
    })))
}

/// `GET /platform/algo/runs` -- recent runs for a bot.
pub async fn runs(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, q.bot_id, q.venue.as_deref()).await?;
    let limit = clamp_limit(q.limit, 50);
    let rows = db::platform_algo::list_runs(database.pool(), bot.id, limit)
        .await
        .map_err(|e| ApiError::internal(format!("list runs failed: {e}")))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "runs": rows,
    })))
}

/// `GET /platform/algo/decisions` -- recent master decisions.
pub async fn decisions(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(q): ApiQuery<DecisionsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, q.bot_id, q.venue.as_deref()).await?;
    let symbol = q
        .symbol
        .map(|s| s.trim().to_uppercase())
        .filter(|s| !s.is_empty());
    let limit = clamp_limit(q.limit, 50);
    let rows = db::platform_algo::list_decisions(database.pool(), bot.id, symbol.as_deref(), limit)
        .await
        .map_err(|e| ApiError::internal(format!("list decisions failed: {e}")))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "decisions": rows,
    })))
}

/// `GET /platform/algo/orders` -- recent paper orders.
pub async fn orders(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, q.bot_id, q.venue.as_deref()).await?;
    let limit = clamp_limit(q.limit, 100);
    let rows = db::platform_algo::list_orders(database.pool(), bot.id, limit)
        .await
        .map_err(|e| ApiError::internal(format!("list orders failed: {e}")))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "orders": rows,
    })))
}

/// `GET /platform/algo/positions` -- recent paper positions (open and closed).
pub async fn positions(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, q.bot_id, q.venue.as_deref()).await?;
    let limit = clamp_limit(q.limit, 100);
    let rows = db::platform_algo::list_positions(database.pool(), bot.id, limit)
        .await
        .map_err(|e| ApiError::internal(format!("list positions failed: {e}")))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "positions": rows,
    })))
}

/// `GET /platform/algo/slaves/health` -- per-slave report/vote/veto summary.
pub async fn slaves_health(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(q): ApiQuery<BotQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, q.bot_id, q.venue.as_deref()).await?;
    let rows = db::platform_algo::slave_health(database.pool(), bot.id)
        .await
        .map_err(|e| ApiError::internal(format!("slave health failed: {e}")))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "slaves": rows,
    })))
}

/// Request body for pause/resume/kill-switch operator controls.
#[derive(Debug, Deserialize, Default)]
pub struct BotControlRequest {
    /// Explicit bot id.
    pub bot_id: Option<uuid::Uuid>,
    /// Venue fallback when `bot_id` is omitted.
    pub venue: Option<String>,
    /// Operator reason (recorded in the audit log line).
    pub reason: Option<String>,
    /// Kill-switch target state (defaults to `true`).
    pub enabled: Option<bool>,
}

/// `POST /platform/algo/kill-switch` -- engage/disengage the hard kill switch.
/// Engaging also marks the bot `killed`; disengaging leaves it `paused` so a
/// separate `resume` is required before entries can open again.
pub async fn kill_switch(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<BotControlRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    let enabled = req.enabled.unwrap_or(true);
    db::platform_algo::set_bot_kill_switch(database.pool(), bot.id, enabled)
        .await
        .map_err(|e| ApiError::internal(format!("set kill switch failed: {e}")))?;
    if enabled {
        db::platform_algo::set_bot_status(database.pool(), bot.id, "killed")
            .await
            .map_err(|e| ApiError::internal(format!("set bot status failed: {e}")))?;
    } else if bot.status == "killed" {
        db::platform_algo::set_bot_status(database.pool(), bot.id, "paused")
            .await
            .map_err(|e| ApiError::internal(format!("set bot status failed: {e}")))?;
    }
    tracing::warn!(
        bot_id = %bot.id,
        enabled,
        reason = req.reason.as_deref().unwrap_or(""),
        "platform algo kill switch updated"
    );
    let updated = db::platform_algo::get_bot(database.pool(), bot.id)
        .await
        .map_err(|e| ApiError::internal(format!("reload bot failed: {e}")))?
        .ok_or_else(|| ApiError::not_found(format!("platform bot {} not found", bot.id)))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "kill_switch": updated.kill_switch,
        "bot": updated,
    })))
}

/// `POST /platform/algo/pause` -- stop new entries (exits still run).
pub async fn pause(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<BotControlRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    db::platform_algo::set_bot_status(database.pool(), bot.id, "paused")
        .await
        .map_err(|e| ApiError::internal(format!("pause bot failed: {e}")))?;
    tracing::info!(
        bot_id = %bot.id,
        reason = req.reason.as_deref().unwrap_or(""),
        "platform algo bot paused"
    );
    let updated = db::platform_algo::get_bot(database.pool(), bot.id)
        .await
        .map_err(|e| ApiError::internal(format!("reload bot failed: {e}")))?
        .ok_or_else(|| ApiError::not_found(format!("platform bot {} not found", bot.id)))?;
    Ok(Json(serde_json::json!({ "ok": true, "bot": updated })))
}

/// `POST /platform/algo/resume` -- return a bot to `active` and clear the kill
/// switch.
pub async fn resume(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<BotControlRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    db::platform_algo::set_bot_kill_switch(database.pool(), bot.id, false)
        .await
        .map_err(|e| ApiError::internal(format!("clear kill switch failed: {e}")))?;
    db::platform_algo::set_bot_status(database.pool(), bot.id, "active")
        .await
        .map_err(|e| ApiError::internal(format!("resume bot failed: {e}")))?;
    tracing::info!(
        bot_id = %bot.id,
        reason = req.reason.as_deref().unwrap_or(""),
        "platform algo bot resumed"
    );
    let updated = db::platform_algo::get_bot(database.pool(), bot.id)
        .await
        .map_err(|e| ApiError::internal(format!("reload bot failed: {e}")))?
        .ok_or_else(|| ApiError::not_found(format!("platform bot {} not found", bot.id)))?;
    Ok(Json(serde_json::json!({ "ok": true, "bot": updated })))
}

/// Query for summary endpoint.
#[derive(Debug, Deserialize)]
pub struct SummaryQuery {
    /// Explicit bot id.
    pub bot_id: Option<uuid::Uuid>,
    /// Venue to resolve `platform-master` by when `bot_id` is omitted.
    pub venue: Option<String>,
    /// Maximum recent decisions to include.
    pub limit: Option<i64>,
}

/// `GET /platform/algo/summary` -- operator dashboard summary: latest run,
/// decision/reason breakdown, slave health, and portfolio snapshot.
pub async fn summary(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(q): ApiQuery<SummaryQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, q.bot_id, q.venue.as_deref()).await?;
    let limit = clamp_limit(q.limit, 50);
    let latest_run = db::platform_algo::list_runs(database.pool(), bot.id, 1)
        .await
        .map_err(|e| ApiError::internal(format!("list runs failed: {e}")))?
        .into_iter()
        .next();
    let decisions = db::platform_algo::list_decisions(database.pool(), bot.id, None, limit)
        .await
        .map_err(|e| ApiError::internal(format!("list decisions failed: {e}")))?;
    let mut reason_breakdown: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    let mut decision_breakdown: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    for row in &decisions {
        *decision_breakdown.entry(row.decision.clone()).or_insert(0) += 1;
        let reason = reason_code(&row.decision, &row.explanation, &row.disagreements);
        let key = format!("{}:{reason}", row.decision);
        *reason_breakdown.entry(key).or_insert(0) += 1;
    }
    let slaves = db::platform_algo::slave_health(database.pool(), bot.id)
        .await
        .map_err(|e| ApiError::internal(format!("slave health failed: {e}")))?;
    let open_positions = db::platform_algo::list_open_positions(database.pool(), bot.id)
        .await
        .unwrap_or_default();
    let open_position_count = open_positions.len();
    let realized_pnl = db::platform_algo::realized_pnl_total(database.pool(), bot.id)
        .await
        .unwrap_or(0.0);
    Ok(Json(serde_json::json!({
        "ok": true,
        "bot": bot,
        "latest_run": latest_run,
        "open_positions": open_positions,
        "open_position_count": open_position_count,
        "realized_pnl": realized_pnl,
        "decision_breakdown": decision_breakdown,
        "reason_breakdown": reason_breakdown,
        "slaves": slaves,
        "recent_decisions": decisions,
    })))
}

/// Request body for replay endpoint.
#[derive(Debug, Deserialize)]
pub struct ReplayRequest {
    /// Run id to replay.
    pub run_id: uuid::Uuid,
    /// Symbol within the run.
    pub symbol: String,
}

/// `POST /platform/algo/replay` -- re-fuse stored slave reports for a run/symbol
/// under the current fusion policy and report whether the stored decision matches.
pub async fn replay(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<ReplayRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let symbol = req.symbol.trim().to_uppercase();
    if symbol.is_empty() {
        return Err(ApiError::bad_request("INVALID_SYMBOL", "symbol is required"));
    }
    let run = db::platform_algo::get_run(database.pool(), req.run_id)
        .await
        .map_err(|e| ApiError::internal(format!("get run failed: {e}")))?
        .ok_or_else(|| ApiError::not_found(format!("platform run {} not found", req.run_id)))?;
    let bot = db::platform_algo::get_bot(database.pool(), run.bot_id)
        .await
        .map_err(|e| ApiError::internal(format!("get bot failed: {e}")))?
        .ok_or_else(|| ApiError::not_found(format!("platform bot {} not found", run.bot_id)))?;
    let decisions = db::platform_algo::list_decisions_for_run(database.pool(), req.run_id, &symbol)
        .await
        .map_err(|e| ApiError::internal(format!("list decisions failed: {e}")))?;
    let stored = decisions.into_iter().next().ok_or_else(|| {
        ApiError::not_found(format!(
            "no stored decision for run {} symbol {}",
            req.run_id, symbol
        ))
    })?;
    let report_rows =
        db::platform_algo::list_slave_reports_for_run(database.pool(), req.run_id, &symbol)
            .await
            .map_err(|e| ApiError::internal(format!("list slave reports failed: {e}")))?;
    if report_rows.is_empty() {
        return Err(ApiError::not_found(format!(
            "no stored slave reports for run {} symbol {}",
            req.run_id, symbol
        )));
    }
    let mut reports = Vec::with_capacity(report_rows.len());
    for row in &report_rows {
        let report: platform_algo::SlaveReport = serde_json::from_value(row.report.clone())
            .map_err(|e| {
                ApiError::internal(format!(
                    "stored slave report {} is invalid: {e}",
                    row.slave_id
                ))
            })?;
        reports.push(report);
    }
    let policy = platform_algo::FusionPolicy::default();
    let comparison = replay_stored_decision(
        &symbol,
        stored.as_of_ns,
        &stored.decision,
        stored.score,
        &reports,
        policy,
        bot.kill_switch,
    );
    Ok(Json(serde_json::json!({
        "ok": true,
        "run": run,
        "bot_id": bot.id,
        "symbol": symbol,
        "stored_decision_id": stored.id,
        "comparison": comparison,
        "policy": policy,
        "slave_reports": report_rows.len(),
    })))
}

/// Execute one scheduler tick: resolve the configured symbol universe/ladder
/// from the persisted `platform-master` bot row (falling back to the supplied
/// defaults), then run one paper cycle. Public so integration tests can drive a
/// scheduled cycle with fixture data without starting the background loop.
///
/// # Errors
/// Returns `409 RUN_IN_PROGRESS` when another run holds the single-flight lock,
/// or any validation/DB error from the run itself.
pub async fn run_scheduled_once(
    state: AppState,
    venue: &str,
    default_symbols: Vec<String>,
    default_ladder: &str,
    lookback: usize,
) -> Result<serde_json::Value, ApiError> {
    let mut symbols = default_symbols;
    let mut ladder = default_ladder.to_string();
    let mut resolved_venue = venue.to_string();
    let mut bot_id: Option<uuid::Uuid> = None;
    if let Some(db) = state.db.as_ref() {
        // The operator-selected active bot wins across venues; otherwise fall
        // back to the configured default venue's master bot.
        let active = match db::platform_algo::active_bot_id(db.pool()).await {
            Ok(Some(active_id)) => db::platform_algo::get_bot(db.pool(), active_id)
                .await
                .ok()
                .flatten(),
            _ => None,
        };
        let chosen = match active {
            Some(bot) => Some(bot),
            None => db::platform_algo::find_bot_by_name(db.pool(), PLATFORM_BOT_NAME, venue)
                .await
                .ok()
                .flatten(),
        };
        if let Some(bot) = chosen {
            bot_id = Some(bot.id);
            resolved_venue = bot.venue.clone();
            if let Some(configured) = symbols_from_json(&bot.symbol_universe) {
                symbols = configured;
            }
            if let Some(configured) = ladder_from_json(&bot.ladder) {
                if parse_ladder(&configured).is_ok() {
                    ladder = configured;
                }
            }
        }
    }
    let req = RunOnceRequest {
        symbols,
        ladder: Some(ladder),
        lookback: Some(lookback),
        venue: Some(resolved_venue),
        persist: Some(true),
        capital: None,
        bot_id,
    };
    run_once_inner(state, req).await.map(|Json(v)| v)
}

/// Background scheduler for platform algo bot (paper, watchlist). Disabled unless PLATFORM_ALGO_ENABLED=true.
pub fn spawn(state: AppState) {
    let enabled = std::env::var("PLATFORM_ALGO_ENABLED").ok().as_deref() == Some("true");
    if !enabled {
        if let Some(db) = state.db.clone() {
            tokio::spawn(async move { jobs::restore(&db).await; });
        }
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
    let env_cadence = std::env::var("PLATFORM_ALGO_CADENCE_SEC")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(300);
    let venue = default_venue();
    tracing::info!(?symbols, %ladder, cadence = env_cadence, %venue, "platform algo scheduler enabled");
    let lab_state = state.clone();
    let trading_venue = venue.clone();
    let trading_symbols = symbols.clone();
    let trading_ladder = ladder.clone();
    let lab_enabled = std::env::var("PLATFORM_ALGO_LAB_ENABLED")
        .ok().as_deref().map(|v| v != "false" && v != "0").unwrap_or(true);
    tokio::spawn(async move {
        if let Some(db) = state.db.as_ref() { jobs::restore(db).await; }
        // Each cycle resolves the operator-selected active bot (falling back to
        // the env default venue's platform-master bot) so the scheduler follows
        // that bot's venue, symbol universe, ladder, Deriv binding and cadence.
        let mut first_cycle = true;
        loop {
            let selected_bot = if let Some(db) = state.db.as_ref() {
                let active = match db::platform_algo::active_bot_id(db.pool()).await {
                    Ok(Some(active_id)) => db::platform_algo::get_bot(db.pool(), active_id)
                        .await
                        .ok()
                        .flatten(),
                    _ => None,
                };
                match active {
                    Some(bot) => Some(bot),
                    None => db::platform_algo::find_bot_by_name(
                        db.pool(),
                        PLATFORM_BOT_NAME,
                        &trading_venue,
                    )
                    .await
                    .ok()
                    .flatten(),
                }
            } else {
                None
            };
            let cadence = selected_bot
                .as_ref()
                .map(|bot| bot.cadence_sec.max(60) as u64)
                .unwrap_or(env_cadence);
            if !first_cycle {
                tokio::time::sleep(std::time::Duration::from_secs(cadence.max(60))).await;
            }
            first_cycle = false;
            match run_scheduled_once(
                state.clone(),
                &trading_venue,
                trading_symbols.clone(),
                &trading_ladder,
                200,
            )
            .await
            {
                Ok(v) => {
                    tracing::info!(result=%v, "platform algo run complete");
                    // Best-effort auto-reconcile for the bot that just ran.
                    if let Some(db) = state.db.as_ref() {
                        let ran_bot = match v
                            .get("bot_id")
                            .and_then(serde_json::Value::as_str)
                            .and_then(|id| uuid::Uuid::parse_str(id).ok())
                        {
                            Some(id) => db::platform_algo::get_bot(db.pool(), id)
                                .await
                                .ok()
                                .flatten(),
                            None => selected_bot.clone(),
                        };
                        if let Some(bot) = ran_bot {
                            if bot.mode == "live" && !bot.kill_switch && bot.status == "active" {
                                match reconcile_live_orders_for_bot(&state, db, &bot).await {
                                    Ok(r) => {
                                        let fills = r.get("details").and_then(serde_json::Value::as_array)
                                            .into_iter().flatten().filter(|item| {
                                                item.get("status_changed").and_then(serde_json::Value::as_bool) == Some(true)
                                                    && item.get("status").and_then(serde_json::Value::as_str) == Some("filled")
                                            }).map(|item| {
                                                let pnl = item.get("realized_pnl").and_then(serde_json::Value::as_f64)
                                                    .map(|v| format!(" · realized P/L {v:+.2}")).unwrap_or_default();
                                                format!("LIVE {} {} {} qty {} @ {}{}", item.get("action").and_then(serde_json::Value::as_str).unwrap_or("order"), item.get("symbol").and_then(serde_json::Value::as_str).unwrap_or("?"), item.get("side").and_then(serde_json::Value::as_str).unwrap_or("?"), item.get("filled_qty").and_then(serde_json::Value::as_f64).unwrap_or(0.0), item.get("avg_price").and_then(serde_json::Value::as_f64).unwrap_or(0.0), pnl)
                                            }).collect::<Vec<_>>();
                                        if !fills.is_empty() {
                                            notify_platform_algo_telegram(format!("Platform algo live fills\n{}", fills.join("\n")));
                                        }
                                        tracing::info!(result=%r, "platform algo live reconcile complete");
                                    }
                                    Err(e) => tracing::warn!(error=?e, "platform algo live reconcile failed"),
                                }
                            }
                        }
                    }
                }
                Err(e) if e.code() == "RUN_IN_PROGRESS" => {
                    tracing::warn!("platform algo tick skipped: previous run still active");
                }
                Err(e) => tracing::warn!(error=?e, "platform algo run failed"),
            }
        }
    });
    if lab_enabled {
        let lab_cadence = std::env::var("PLATFORM_ALGO_LAB_CADENCE_SEC")
            .ok().and_then(|v| v.parse::<u64>().ok()).filter(|v| *v >= 21_600).unwrap_or(86_400);
        tracing::info!(cadence = lab_cadence, "autonomous platform strategy lab enabled");
        tokio::spawn(async move {
            // Let the first scheduled market cycle create/restore the bot first.
            tokio::time::sleep(std::time::Duration::from_secs(90)).await;
            loop {
                let Some(database) = lab_state.db.as_ref() else {
                    tracing::warn!("autonomous platform lab skipped: database is unavailable");
                    tokio::time::sleep(std::time::Duration::from_secs(lab_cadence)).await;
                    continue;
                };
                match db::platform_algo::find_bot_by_name(database.pool(), PLATFORM_BOT_NAME, &venue).await {
                    Ok(Some(bot)) => {
                        let lab_symbols = symbols_from_json(&bot.symbol_universe).unwrap_or_else(|| symbols.clone())
                            .into_iter().take(8).collect::<Vec<_>>();
                        let lab_ladder = ladder_from_json(&bot.ladder).filter(|v| parse_ladder(v).is_ok())
                            .unwrap_or_else(|| ladder.clone());
                        let neural_architectures = if crate::platform_neural::configured() {
                            let raw = std::env::var("PLATFORM_ALGO_LAB_NEURAL_ARCHITECTURES")
                                .unwrap_or_else(|_| "cnn,transformer,lstm,gru,ohlc_encoder".into());
                            let requested = raw.split(',').map(|v| v.trim().to_ascii_lowercase())
                                .filter(|v| !v.is_empty()).collect::<Vec<_>>();
                            if crate::platform_neural::valid_architectures(&requested) { requested } else { Vec::new() }
                        } else { Vec::new() };
                        let train_request = jobs::TrainBySymbol {
                            symbols: lab_symbols.clone(), timeframe: Some("15m".into()),
                            lookback_bars: Some(2500), config: None,
                            neural_architectures: (!neural_architectures.is_empty()).then_some(neural_architectures),
                            neural_epochs: Some(5),
                        };
                        if let Err(error) = jobs::train(
                            State(lab_state.clone()), PlatformAdmin, Json(train_request),
                        ).await {
                            tracing::warn!(error = %error.message(), "autonomous lab training job could not start");
                        }
                        let search_request = PlatformSearchRequest {
                            bot_id: Some(bot.id), venue: Some(venue.clone()), symbols: Some(lab_symbols),
                            ladder: Some(lab_ladder), lookback_bars: Some(400),
                            min_completed_candles: Some(30), train_fraction: Some(0.7),
                            objective: Some(platform_algo::BacktestObjective::EdgeScore),
                            max_candidates: Some(48), execution: None, slave_universe: None,
                            auto_promote_qualified: Some(true),
                        };
                        match backtest_search(
                            State(lab_state.clone()), PlatformAdmin, Json(search_request),
                        ).await {
                            Ok(Json(job)) => tracing::info!(result = %job, "autonomous strategy lab started"),
                            Err(error) => tracing::warn!(error = %error.message(), "autonomous strategy lab could not start"),
                        }
                        // The LLM strategy lab: invent, research, backtest and
                        // deploy new slaves. It never runs when the loop model
                        // is not configured.
                        if crate::platform_algo_llm::LoopLlmConfig::from_env().is_some() {
                            match crate::platform_algo_lab::run_cycle(
                                &lab_state, Some(bot.id), Some(venue.as_str()), None,
                            ).await {
                                Ok(result) => tracing::info!(result = %result, "autonomous llm strategy lab finished"),
                                Err(error) => tracing::warn!(error = %error.message(), "autonomous llm strategy lab skipped"),
                            }
                        }
                    }
                    Ok(None) => tracing::info!("autonomous platform lab waiting for first platform bot cycle"),
                    Err(error) => tracing::warn!(%error, "autonomous platform lab could not load bot"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(lab_cadence)).await;
            }
        });
    }
}

/// Request body for live arm.
#[derive(Debug, Deserialize)]
pub struct LiveArmRequest {
    /// Explicit bot id.
    pub bot_id: Option<uuid::Uuid>,
    /// Venue fallback when `bot_id` is omitted.
    pub venue: Option<String>,
    /// Confirmation token; must match `PLATFORM_ALGO_LIVE_CONFIRM_TOKEN`.
    pub confirm_token: String,
    /// Arm dry-run/shadow mode (default true; real send requires false and env gates).
    pub dry_run: Option<bool>,
    /// Max notional per order in quote currency.
    pub max_notional_usd: Option<f64>,
    /// Max live orders per run.
    pub max_orders_per_run: Option<i64>,
    /// Optional expiry in seconds from now.
    pub expires_in_sec: Option<i64>,
    /// Operator reason.
    pub reason: Option<String>,
}

/// `GET /platform/algo/live/status` - live gate/arm status (fail-closed).
pub async fn live_status(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(q): ApiQuery<BotQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, q.bot_id, q.venue.as_deref()).await?;
    let arm = db::platform_algo::get_live_arm(database.pool(), bot.id)
        .await
        .map_err(|e| ApiError::internal(format!("get live arm failed: {e}")))?;
    let cfg = platform_algo::live::LiveGateConfig::from_env();
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let arm_state = arm.as_ref().map(|a| platform_algo::live::LiveArmState {
        bot_id: a.bot_id.to_string(),
        armed: a.armed,
        dry_run: a.dry_run,
        expires_at_ns: a.expires_at,
        max_notional_usd: a.max_notional_usd,
        max_orders_per_run: a.max_orders_per_run.max(0) as u32,
        reason: a.reason.clone(),
    });
    let gate = platform_algo::live::evaluate_live_gates(
        &cfg,
        arm_state.as_ref(),
        bot.mode == "live",
        &bot.venue,
        now_ns,
        0.0,
        0,
    );
    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "bot_mode": bot.mode,
        "arm": arm,
        "gate": gate,
        "config": {
            "live_enabled": cfg.live_enabled,
            "dry_run": cfg.dry_run,
            "max_notional_usd": cfg.max_notional_usd,
            "max_orders_per_run": cfg.max_orders_per_run,
            "allowed_venues": cfg.allowed_venues,
            "confirm_token_configured": cfg.confirm_token.is_some(),
        }
    })))
}

/// `POST /platform/algo/live/arm` - explicitly arm live mode (defaults to shadow/dry-run).
pub async fn live_arm(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<LiveArmRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    let cfg = platform_algo::live::LiveGateConfig::from_env();
    let expected = cfg.confirm_token.clone().ok_or_else(|| {
        ApiError::coded(
            StatusCode::SERVICE_UNAVAILABLE,
            "LIVE_CONFIRM_NOT_CONFIGURED",
            "PLATFORM_ALGO_LIVE_CONFIRM_TOKEN is not configured",
        )
    })?;
    if req.confirm_token.trim() != expected {
        return Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            "INVALID_CONFIRM_TOKEN",
            "live confirmation token is invalid",
        ));
    }
    let dry_run = req.dry_run.unwrap_or(true);
    let max_notional_usd = req
        .max_notional_usd
        .or(Some(cfg.max_notional_usd))
        .unwrap_or(0.0)
        .max(0.0);
    let max_orders_per_run = req.max_orders_per_run.unwrap_or(cfg.max_orders_per_run as i64).max(0) as i32;
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let expires_at_ns = req
        .expires_in_sec
        .filter(|s| *s > 0)
        .map(|s| now_ns + s * 1_000_000_000);
    let hash = format!("{:x}", md5_like(&req.confirm_token));
    let row = db::platform_algo::upsert_live_arm(
        database.pool(),
        bot.id,
        true,
        dry_run,
        Some(&hash),
        Some("platform-admin"),
        req.reason.as_deref(),
        max_notional_usd,
        max_orders_per_run,
        Some(now_ns),
        expires_at_ns,
    )
    .await
    .map_err(|e| ApiError::internal(format!("upsert live arm failed: {e}")))?;
    tracing::warn!(bot_id=%bot.id, dry_run, max_notional_usd, max_orders_per_run, "platform algo live arm updated");
    let _ = db::platform_algo::record_operator_action(database.pool(), Some(bot.id), "platform-admin", "live_arm", serde_json::json!({"dry_run":dry_run,"max_notional_usd":max_notional_usd,"max_orders_per_run":max_orders_per_run,"expires_at_ns":expires_at_ns,"reason":req.reason})).await;
    Ok(Json(serde_json::json!({"ok": true, "arm": row})))
}

/// `POST /platform/algo/live/disarm` - disarm live mode.
pub async fn live_disarm(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<BotControlRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    let row = db::platform_algo::upsert_live_arm(
        database.pool(),
        bot.id,
        false,
        true,
        None,
        Some("platform-admin"),
        req.reason.as_deref(),
        0.0,
        0,
        None,
        None,
    )
    .await
    .map_err(|e| ApiError::internal(format!("disarm live failed: {e}")))?;
    tracing::warn!(bot_id=%bot.id, "platform algo live disarmed");
    let _ = db::platform_algo::record_operator_action(database.pool(), Some(bot.id), "platform-admin", "live_disarm", serde_json::json!({"reason":req.reason})).await;
    Ok(Json(serde_json::json!({"ok": true, "arm": row})))
}

fn md5_like(input: &str) -> u64 {
    // Non-cryptographic confirmation marker for audit only (never used for auth).
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    input.hash(&mut h);
    h.finish()
}

/// `GET /platform/algo/live/shadow-report` - dry-run/shadow report for recent decisions.
pub async fn live_shadow_report(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, q.bot_id, q.venue.as_deref()).await?;
    let limit = clamp_limit(q.limit, 50);
    let decisions = db::platform_algo::list_decisions(database.pool(), bot.id, None, limit)
        .await
        .map_err(|e| ApiError::internal(format!("list decisions failed: {e}")))?;
    let arm = db::platform_algo::get_live_arm(database.pool(), bot.id)
        .await
        .map_err(|e| ApiError::internal(format!("get live arm failed: {e}")))?;
    let cfg = platform_algo::live::LiveGateConfig::from_env();
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let arm_state = arm.as_ref().map(|a| platform_algo::live::LiveArmState {
        bot_id: a.bot_id.to_string(),
        armed: a.armed,
        dry_run: a.dry_run,
        expires_at_ns: a.expires_at,
        max_notional_usd: a.max_notional_usd,
        max_orders_per_run: a.max_orders_per_run.max(0) as u32,
        reason: a.reason.clone(),
    });
    let mut would_send = 0usize;
    let mut would_block = 0usize;
    let mut shadow = Vec::new();
    for d in &decisions {
        let notional = bot.capital * (bot.max_position_pct / 100.0);
        let gate = platform_algo::live::evaluate_live_gates(
            &cfg,
            arm_state.as_ref(),
            bot.mode == "live",
            &bot.venue,
            now_ns,
            notional,
            0,
        );
        let actionable = matches!(d.decision.as_str(), "BUY" | "SELL");
        if actionable && gate.allow_live_send {
            would_send += 1;
        }
        if actionable && !gate.allow_live_send {
            would_block += 1;
        }
        shadow.push(serde_json::json!({
            "decision_id": d.id,
            "symbol": d.symbol,
            "decision": d.decision,
            "score": d.score,
            "actionable": actionable,
            "gate": gate,
        }));
    }
    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "bot_mode": bot.mode,
        "arm": arm,
        "config": {
            "live_enabled": cfg.live_enabled,
            "dry_run": cfg.dry_run,
            "confirm_token_configured": cfg.confirm_token.is_some(),
            "max_notional_usd": cfg.max_notional_usd,
            "max_orders_per_run": cfg.max_orders_per_run,
        },
        "summary": {
            "decisions": decisions.len(),
            "actionable_would_send": would_send,
            "actionable_would_block": would_block,
        },
        "decisions": shadow,
    })))
}

#[derive(Debug, Clone)]
struct LiveSendResult {
    status: String,
    venue_order_id: Option<String>,
    venue_response: serde_json::Value,
    filled_at_ns: Option<i64>,
    quantity: f64,
    deriv_account_id: Option<String>,
    deriv_environment: Option<String>,
}

fn constraints_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, (trading_engine::SymbolConstraints, i64)>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, (trading_engine::SymbolConstraints, i64)>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}
async fn send_deriv_demo_market_order(
    state: &AppState,
    selected_account_id: Option<&str>,
    selected_environment: Option<&str>,
    broker_account_ref: Option<&str>,
    symbol: &str,
    client_order_id: &str,
    side: platform_algo::OrderSide,
    stake_usd: f64,
) -> Result<LiveSendResult, String> {
    if !stake_usd.is_finite() || stake_usd <= 0.0 {
        return Err("invalid Deriv stake".to_string());
    }

    // Preferred simple setup: one PAT env. The operator picks demo/real in the
    // platform admin UI (persisted as deriv_account_id/deriv_environment); when
    // nothing is picked we auto-select a demo account. Real is fail-closed
    // unless it was explicitly selected and confirmed in the UI.
    let resolved = resolve_platform_deriv_account(
        state,
        selected_account_id,
        selected_environment,
        broker_account_ref,
    )
    .await?;
    let account_id = resolved.account_id;
    let currency = resolved.currency;
    let environment = resolved.environment;
    let token = resolved.token;

    let code = ::market_data::deriv::code_for_namespaced(symbol)
        .ok_or_else(|| format!("`{symbol}` is not a Deriv instrument"))?;
    let adapter = trading_engine::deriv::DerivAdapter::new(
        ::market_data::deriv_trade::DerivTradingGateway::from_env(),
        account_id.clone(),
        token,
        code,
        currency,
    )
    .with_environment(environment.clone());
    // Deriv publishes a per-instrument multiplier ladder (Volatility 100
    // accepts 40/100/... not 50; Volatility 50 starts at 80). Resolve the
    // adapter's configured rung against the venue's list before placing the
    // proposal so a wrong default cannot silently reject every entry.
    let leverage = match ::market_data::deriv::DerivClient::from_env()
        .multiplier_options(code)
        .await
    {
        Ok(options) if !options.is_empty() => ::market_data::deriv::DerivClient::compatible_multiplier(
            adapter.leverage(),
            &options,
        ),
        _ => adapter.leverage(),
    };
    let adapter = adapter.with_leverage(leverage);
    let order = trading_engine::OrderRequest {
        client_order_id: client_order_id.to_string(),
        symbol: symbol.to_string(),
        side: match side {
            platform_algo::OrderSide::Buy => trading_engine::OrderSide::Buy,
            platform_algo::OrderSide::Sell => trading_engine::OrderSide::Sell,
        },
        quantity: stake_usd,
        order_type: trading_engine::OrderType::Market,
    };
    let ack = trading_engine::ExchangeAdapter::place_order(&adapter, order)
        .await
        .map_err(|e| format!("Deriv place_order failed: {e}"))?;
    let filled_at_ns = chrono::Utc::now().timestamp_nanos_opt();
    let demo_only = environment != "real";
    let venue_response = serde_json::json!({
        "client_order_id": ack.client_order_id,
        "exchange_order_id": ack.exchange_order_id,
        "status": ack.status.as_str(),
        "filled_qty": ack.filled_qty,
        "avg_price": ack.avg_price,
        "multiplier": leverage,
        "deriv_environment": environment,
        "demo_only": demo_only,
    });
    Ok(LiveSendResult {
        status: ack.status.as_str().to_ascii_lowercase(),
        venue_order_id: Some(ack.exchange_order_id),
        venue_response,
        filled_at_ns,
        quantity: stake_usd,
        deriv_account_id: Some(account_id),
        deriv_environment: Some(environment),
    })
}

/// Close one Deriv open contract early at market (sell with price 0).
async fn close_deriv_contract(
    state: &AppState,
    selected_account_id: Option<&str>,
    selected_environment: Option<&str>,
    broker_account_ref: Option<&str>,
    contract_id: u64,
    stake: f64,
) -> Result<LiveSendResult, String> {
    if contract_id == 0 {
        return Err("invalid Deriv contract id".to_string());
    }
    let resolved = resolve_platform_deriv_account(
        state,
        selected_account_id,
        selected_environment,
        broker_account_ref,
    )
    .await?;
    let expected_currency = if resolved.currency.trim().is_empty() {
        None
    } else {
        Some(resolved.currency.clone())
    };
    let gateway = ::market_data::deriv_trade::DerivTradingGateway::from_env();
    let (verified, sold_for) = gateway
        .session_checked(
            &resolved.account_id,
            &resolved.token,
            Some(&resolved.environment),
            expected_currency.as_deref(),
            |mut session| Box::pin(async move { session.sell(contract_id, 0.0).await }),
        )
        .await
        .map_err(|e| format!("Deriv close contract failed: {e}"))?;
    let filled_at_ns = chrono::Utc::now().timestamp_nanos_opt();
    let venue_response = serde_json::json!({
        "contract_id": contract_id.to_string(),
        "sold_for": sold_for,
        "status": "filled",
        "deriv_environment": verified.environment,
        "deriv_account_id": verified.account_id,
        "demo_only": verified.environment != "real",
        "closed_at_market": true,
    });
    Ok(LiveSendResult {
        status: "filled".to_string(),
        venue_order_id: Some(contract_id.to_string()),
        venue_response,
        filled_at_ns,
        quantity: stake.max(0.0),
        deriv_account_id: Some(verified.account_id),
        deriv_environment: Some(verified.environment),
    })
}

async fn send_live_market_order(
    venue: &str,
    symbol: &str,
    client_order_id: &str,
    side: platform_algo::OrderSide,
    quantity: f64,
    reference_price: f64,
) -> Result<LiveSendResult, String> {
    if !venue.eq_ignore_ascii_case("binance") {
        return Err(format!("unsupported live venue: {venue} (only binance supported)"));
    }
    if !quantity.is_finite() || quantity <= 0.0 {
        return Err("invalid live order quantity".to_string());
    }
    let creds = trading_engine::ExchangeCredentials::from_env("BINANCE")
        .map_err(|e| format!("credentials unavailable: {e}"))?;
    let base_url = trading_engine::binance_base_url();
    let rest = trading_engine::BinanceRest::new(&base_url, symbol, creds);

    // Fail-closed: enforce venue symbol constraints (lot size / min notional). Cached for 10 min.
    let cache_key = format!("{}:{}", venue.to_ascii_lowercase(), symbol.to_ascii_uppercase());
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let constraints = if let Some((c, ts)) = constraints_cache().lock().ok().and_then(|m| m.get(&cache_key).cloned()) {
        if now_ns - ts < 600_000_000_000 { Some(c) } else { None }
    } else { None };
    let constraints = match constraints {
        Some(c) => c,
        None => {
            let c = rest
                .symbol_constraints()
                .await
                .map_err(|e| format!("failed to fetch symbol constraints: {e}"))?;
            if let Ok(mut m) = constraints_cache().lock() {
                m.insert(cache_key, (c.clone(), now_ns));
            }
            c
        }
    };
    let quantity = constraints
        .normalize_market_qty(quantity, reference_price)
        .map_err(|e| format!("order rejected by constraints: {e}"))?;

    // Balance preflight (fail-closed) using exchange-reported base/quote assets.
    let meta = rest.symbol_meta().await.map_err(|e| format!("failed to fetch symbol meta: {e}"))?;
    if meta.base_asset.is_empty() || meta.quote_asset.is_empty() {
        return Err("symbol meta missing base/quote asset".to_string());
    }
    let (asset, needed) = match side {
        platform_algo::OrderSide::Buy => (meta.quote_asset.clone(), quantity * reference_price),
        platform_algo::OrderSide::Sell => (meta.base_asset.clone(), quantity),
    };
    let free = rest.free_balance(&asset).await.map_err(|e| format!("balance preflight failed for {asset}: {e}"))?;
    if free + 1e-12 < needed {
        return Err(format!("insufficient free balance: asset={asset} free={free} needed={needed}"));
    }

    let req = trading_engine::OrderRequest {
        client_order_id: client_order_id.to_string(),
        symbol: symbol.to_string(),
        side: match side {
            platform_algo::OrderSide::Buy => trading_engine::OrderSide::Buy,
            platform_algo::OrderSide::Sell => trading_engine::OrderSide::Sell,
        },
        quantity,
        order_type: trading_engine::OrderType::Market,
    };
    let ack = trading_engine::ExchangeAdapter::place_order(&rest, req)
        .await
        .map_err(|e| format!("venue place_order failed: {e}"))?;
    let filled_at_ns = chrono::Utc::now().timestamp_nanos_opt();
    let venue_response = serde_json::json!({
        "client_order_id": ack.client_order_id,
        "exchange_order_id": ack.exchange_order_id,
        "status": ack.status.as_str(),
        "filled_qty": ack.filled_qty,
        "avg_price": ack.avg_price,
        "requested_qty_normalized": quantity,
        "constraints": {
            "step_size": constraints.step_size,
            "min_qty": constraints.min_qty,
            "max_qty": constraints.max_qty,
            "min_notional": constraints.min_notional,
        }
    });
    Ok(LiveSendResult {
        status: ack.status.as_str().to_ascii_lowercase(),
        venue_order_id: Some(ack.exchange_order_id),
        venue_response,
        filled_at_ns,
        quantity,
        deriv_account_id: None,
        deriv_environment: None,
    })
}

pub async fn reconcile_live_orders_for_bot(
    state: &AppState,
    database: &db::Database,
    bot: &db::platform_algo::PlatformAlgoBotRow,
) -> Result<serde_json::Value, ApiError> {
    let rows = db::platform_algo::list_live_orders(database.pool(), bot.id, 100)
        .await
        .map_err(|e| ApiError::internal(format!("list live orders failed: {e}")))?;
    let mut checked = 0usize;
    let mut updated = 0usize;
    let mut errors = Vec::new();
    let mut details = Vec::new();

    if bot.venue.eq_ignore_ascii_case("deriv") {
        let (snapshot, cached) = match fetch_deriv_snapshot(state, bot, false).await {
            Ok(v) => v,
            Err(error) => {
                return Ok(serde_json::json!({
                    "ok": false,
                    "bot_id": bot.id,
                    "venue": "deriv",
                    "checked": 0,
                    "updated": 0,
                    "errors": [{"stage": "deriv_snapshot", "error": error}],
                    "details": [],
                }));
            }
        };
        let open_by_id: HashMap<u64, &::market_data::deriv_trade::OpenContract> = snapshot
            .open_contracts
            .iter()
            .map(|c| (c.contract_id, c))
            .collect();
        let closed_by_id: HashMap<u64, &::market_data::deriv_trade::ClosedContract> = snapshot
            .closed_contracts
            .iter()
            .map(|c| (c.contract_id, c))
            .collect();
        for order in rows
            .into_iter()
            .filter(|r| r.execution_mode == "live" && !r.live_dry_run)
        {
            checked += 1;
            let contract_id = order
                .venue_order_id
                .as_deref()
                .map(str::to_string)
                .or_else(|| {
                    order
                        .metadata
                        .get("contract_id")
                        .and_then(|v| v.as_u64().map(|n| n.to_string()).or_else(|| v.as_str().map(str::to_string)))
                })
                .and_then(|raw| raw.trim().parse::<u64>().ok());
            let Some(cid) = contract_id else {
                details.push(serde_json::json!({
                    "order_id": order.id,
                    "client_order_id": order.client_order_id,
                    "symbol": order.symbol,
                    "status": order.status,
                    "error": "missing Deriv contract id",
                }));
                continue;
            };
            let prev_status = order.status.to_ascii_lowercase();
            let is_entry = order.action.eq_ignore_ascii_case("entry");
            let (status, mut venue_response, filled_qty, avg_price, realized_pnl) =
                if let Some(c) = open_by_id.get(&cid) {
                    let status = if is_entry { "open" } else { "pending" };
                    let venue_response = serde_json::json!({
                        "contract_id": cid.to_string(),
                        "status": status,
                        "profit": c.profit,
                        "profit_percentage": c.profit_percentage,
                        "current_spot": c.current_spot,
                        "entry_spot": c.entry_spot.or(c.entry_tick),
                        "buy_price": c.buy_price,
                        "is_valid_to_sell": c.is_valid_to_sell,
                        "reconciled": true,
                        "source": "deriv_portfolio",
                        "cached": cached,
                    });
                    let filled_qty = if is_entry {
                        c.buy_price.unwrap_or(order.quantity)
                    } else {
                        order.quantity
                    };
                    let avg_price = if is_entry {
                        c.entry_spot.or(c.entry_tick).or(c.buy_price)
                    } else {
                        c.current_spot
                    };
                    (status, venue_response, filled_qty, avg_price, None)
                } else if let Some(c) = closed_by_id.get(&cid) {
                    let status = "filled";
                    let venue_response = serde_json::json!({
                        "contract_id": cid.to_string(),
                        "status": status,
                        "profit": c.profit,
                        "profit_percentage": c.profit_percentage,
                        "entry_spot": c.entry_spot,
                        "exit_spot": c.exit_spot,
                        "buy_price": c.buy_price,
                        "sell_price": c.sell_price,
                        "sell_time": c.sell_time,
                        "reconciled": true,
                        "source": "deriv_profit_table",
                        "cached": cached,
                    });
                    let filled_qty = c.buy_price.unwrap_or(order.quantity);
                    let avg_price = if is_entry {
                        c.entry_spot.or(c.buy_price)
                    } else {
                        c.exit_spot.or(c.sell_price)
                    };
                    let realized_pnl = if is_entry { None } else { c.profit };
                    (status, venue_response, filled_qty, avg_price, realized_pnl)
                } else {
                    let status = "unknown";
                    let venue_response = serde_json::json!({
                        "contract_id": cid.to_string(),
                        "status": status,
                        "reconciled": true,
                        "source": "deriv",
                        "note": "contract not found in open portfolio or profit table",
                    });
                    (status, venue_response, order.quantity, None, None)
                };
            venue_response["deriv_environment"] = serde_json::json!(snapshot.environment.as_str());
            venue_response["deriv_account_id"] = serde_json::json!(snapshot.account_id.as_str());
            if let Err(e) = db::platform_algo::update_order_reconcile_state(
                database.pool(),
                order.id,
                status,
                Some(&cid.to_string()),
                venue_response,
                filled_qty,
                avg_price,
                None,
            )
            .await
            {
                errors.push(serde_json::json!({"order_id": order.id, "error": format!("update failed: {e}")}));
            } else {
                updated += 1;
                details.push(serde_json::json!({
                    "order_id": order.id,
                    "client_order_id": order.client_order_id,
                    "symbol": order.symbol,
                    "action": order.action,
                    "side": order.side,
                    "status": status,
                    "status_changed": prev_status != status,
                    "venue_order_id": cid.to_string(),
                    "filled_qty": filled_qty,
                    "avg_price": avg_price,
                    "realized_pnl": realized_pnl,
                }));
            }
        }
        return Ok(serde_json::json!({
            "ok": errors.is_empty(),
            "bot_id": bot.id,
            "venue": "deriv",
            "checked": checked,
            "updated": updated,
            "errors": errors,
            "details": details,
        }));
    }

    // Group by symbol for per-symbol BinanceRest.
    let mut by_symbol: std::collections::BTreeMap<String, Vec<db::platform_algo::PlatformOrderRow>> = std::collections::BTreeMap::new();
    for row in rows.into_iter().filter(|r| r.execution_mode == "live" && !r.live_dry_run) {
        by_symbol.entry(row.symbol.clone()).or_default().push(row);
    }

    for (symbol, orders) in by_symbol {
        let creds = match trading_engine::ExchangeCredentials::from_env("BINANCE") {
            Ok(c) => c,
            Err(e) => {
                errors.push(serde_json::json!({"symbol": symbol, "error": format!("credentials unavailable: {e}")}));
                continue;
            }
        };
        let base_url = trading_engine::binance_base_url();
        let rest = trading_engine::BinanceRest::new(&base_url, &symbol, creds);
        let reports = match trading_engine::ExchangeAdapter::reconcile(&rest).await {
            Ok(r) => r,
            Err(e) => {
                errors.push(serde_json::json!({"symbol": symbol, "stage":"open_orders", "error": format!("openOrders reconcile failed (will fallback to per-order query): {e}")}));
                Vec::new()
            }
        };
        for order in orders {
            checked += 1;
            let report = if let Some(r) = reports.iter().find(|r| r.client_order_id == order.client_order_id) {
                Ok(r.clone())
            } else {
                rest.query_order(&order.client_order_id).await
            };

            match report {
                Ok(report) => {
                    let status = report.status.as_str().to_ascii_lowercase();
                    let mut realized_pnl = None;
                    let mut venue_response = serde_json::json!({
                        "client_order_id": report.client_order_id,
                        "exchange_order_id": report.exchange_order_id,
                        "status": report.status.as_str(),
                        "filled_qty": report.filled_qty,
                        "avg_price": report.avg_price,
                        "reconciled": true,
                    });
                    // Ingest trades/fills for exact fee/qty accounting (best effort).
                    let mut fee_total = 0.0f64;
                    let mut fee_asset: Option<String> = None;
                    if !report.exchange_order_id.is_empty() {
                        if let Ok(trades) = rest.my_trades_for_order(&report.exchange_order_id).await {
                            venue_response["trade_count"] = serde_json::json!(trades.len());
                            for t in &trades {
                                let trade_id = t.get("id").and_then(|v| v.as_i64().map(|n| n.to_string()).or_else(|| v.as_str().map(|s| s.to_string()))).unwrap_or_default();
                                let qty = t.get("qty").and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).unwrap_or(0.0);
                                let price = t.get("price").and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).unwrap_or(0.0);
                                let quote_qty = t.get("quoteQty").and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).unwrap_or(0.0);
                                let fee = t.get("commission").and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).unwrap_or(0.0);
                                let fee_asset_row = t.get("commissionAsset").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                let is_maker = t.get("isMaker").and_then(|v| v.as_bool()).unwrap_or(false);
                                let traded_at = t.get("time").and_then(|v| v.as_i64()).and_then(|ms| chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms));
                                if !fee_asset_row.is_empty() { fee_asset = Some(fee_asset_row.clone()); }
                                fee_total += fee;
                                let _ = db::platform_algo::insert_fill(database.pool(), &db::platform_algo::NewPlatformFill {
                                    bot_id: bot.id, order_id: Some(order.id), venue: bot.venue.clone(), symbol: order.symbol.clone(),
                                    trade_id, client_order_id: order.client_order_id.clone(), venue_order_id: report.exchange_order_id.clone(),
                                    side: order.side.clone(), qty, price, quote_qty, fee, fee_asset: fee_asset_row, is_maker, traded_at,
                                    metadata: t.clone(),
                                }).await;
                            }
                            venue_response["fee_total"] = serde_json::json!(fee_total);
                            if let Some(fa) = &fee_asset { venue_response["fee_asset"] = serde_json::json!(fa); }
                        }
                    }
                    let prev_status = order.status.to_ascii_lowercase();
                    if let Err(e) = db::platform_algo::update_order_reconcile_state(
                        database.pool(),
                        order.id,
                        &status,
                        Some(&report.exchange_order_id),
                        venue_response.clone(),
                        report.filled_qty,
                        report.avg_price,
                        fee_asset.as_deref(),
                    ).await {
                        errors.push(serde_json::json!({"order_id": order.id, "error": format!("update failed: {e}")}));
                    } else {
                        updated += 1;
                        // Position sync for filled live orders (idempotent by status transition).
                        let became_filled = status == "filled" && prev_status != "filled";
                        if became_filled {
                            let fill_qty = if report.filled_qty > 0.0 { report.filled_qty } else { order.quantity };
                            let fill_price = report.avg_price.unwrap_or(order.price);
                            let now_fill_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
                            if order.action.eq_ignore_ascii_case("entry") && order.side.eq_ignore_ascii_case("buy") {
                                if let Ok(None) = db::platform_algo::get_open_position(database.pool(), bot.id, &order.symbol).await {
                                    let pos = db::platform_algo::NewPlatformPosition {
                                        bot_id: bot.id,
                                        symbol: order.symbol.clone(),
                                        side: "long".to_string(),
                                        leg: "primary".to_string(),
                                        quantity: fill_qty,
                                        entry_price: fill_price,
                                        stop_loss: None,
                                        take_profit: None,
                                        entry_fee: fee_total,
                                        opened_decision_id: order.decision_id,
                                        open_order_id: Some(order.id),
                                        opened_at_ns: now_fill_ns,
                                        metadata: serde_json::json!({"source":"live_reconcile","order_id":order.id, "venue_order_id": report.exchange_order_id}),
                                    };
                                    let _ = db::platform_algo::insert_position(database.pool(), &pos).await;
                                }
                            } else if order.action.eq_ignore_ascii_case("exit") {
                                if let Ok(Some(pos)) = db::platform_algo::get_open_position(database.pool(), bot.id, &order.symbol).await {
                                    let pnl = (fill_price - pos.entry_price) * pos.quantity - fee_total - pos.entry_fee;
                                    if db::platform_algo::close_position(
                                        database.pool(),
                                        pos.id,
                                        fill_price,
                                        fee_total,
                                        pnl,
                                        "live_reconcile",
                                        Some(order.id),
                                        now_fill_ns,
                                    ).await.is_ok() {
                                        realized_pnl = Some(pnl);
                                    }
                                }
                            }
                        }
                    }
                    details.push(serde_json::json!({"order_id": order.id, "client_order_id": order.client_order_id, "symbol": symbol, "action": order.action, "side": order.side, "status": status, "status_changed": prev_status != status, "venue_order_id": report.exchange_order_id, "filled_qty": report.filled_qty, "avg_price": report.avg_price, "realized_pnl": realized_pnl}));
                }
                Err(e) => {
                    details.push(serde_json::json!({"order_id": order.id, "client_order_id": order.client_order_id, "symbol": symbol, "status": "query_failed", "error": format!("{e}")}));
                    errors.push(serde_json::json!({"order_id": order.id, "symbol": symbol, "stage":"query_order", "error": format!("{e}")}));
                }
            }
        }
    }

    Ok(serde_json::json!({
        "ok": errors.is_empty(),
        "bot_id": bot.id,
        "checked": checked,
        "updated": updated,
        "errors": errors,
        "details": details,
    }))
}

/// `POST /platform/algo/live/reconcile` - reconcile recent live orders against venue.
pub async fn live_reconcile(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<BotControlRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    let result = reconcile_live_orders_for_bot(&state, &database, &bot).await?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
pub struct UpdateBotRequest {
    pub bot_id: Option<uuid::Uuid>,
    pub venue: Option<String>,
    pub mode: Option<String>,   // paper | live
    pub status: Option<String>, // active | paused | killed
    pub kill_switch: Option<bool>,
    pub symbol_universe: Option<Vec<String>>,
    pub ladder: Option<Vec<String>>,
    pub cadence_sec: Option<i32>,
    /// Connected broker account UUID (Deriv connection row). Empty string clears it.
    pub broker_account_ref: Option<String>,
}

/// `POST /platform/algo/bot/update` - controlled bot config/mode update.
pub async fn update_bot(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<UpdateBotRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;

    if let Some(mode) = req.mode.as_deref() {
        if mode != "paper" && mode != "live" {
            return Err(ApiError::bad_request("INVALID_MODE", "mode must be 'paper' or 'live'"));
        }
    }
    if let Some(status) = req.status.as_deref() {
        if !matches!(status, "active" | "paused" | "killed") {
            return Err(ApiError::bad_request("INVALID_STATUS", "status must be active|paused|killed"));
        }
    }
    if let Some(cadence) = req.cadence_sec {
        if cadence < 30 || cadence > 3600 {
            return Err(ApiError::bad_request("INVALID_CADENCE", "cadence_sec must be between 30 and 3600"));
        }
    }

    let mut updated = bot.clone();
    if req.mode.is_some() || req.status.is_some() || req.kill_switch.is_some() {
        updated = db::platform_algo::update_bot_operational(
            database.pool(),
            bot.id,
            req.mode.as_deref(),
            req.status.as_deref(),
            req.kill_switch,
        )
        .await
        .map_err(|e| ApiError::internal(format!("update bot operational failed: {e}")))?
        .ok_or_else(|| ApiError::not_found("bot not found"))?;
    }

    if req.symbol_universe.is_some() || req.ladder.is_some() || req.cadence_sec.is_some() || req.broker_account_ref.is_some() {
        let broker_account_ref = req.broker_account_ref.as_ref().map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() { None } else { Some(trimmed.to_string()) }
        });
        if let Some(Some(ref id)) = broker_account_ref {
            uuid::Uuid::parse_str(id).map_err(|_| {
                ApiError::bad_request("INVALID_BROKER_ACCOUNT_REF", "broker_account_ref must be a UUID")
            })?;
        }
        let update = db::platform_algo::PlatformBotConfigUpdate {
            slaves: None,
            symbol_universe: req.symbol_universe.clone().map(|v| serde_json::json!(v)),
            ladder: req.ladder.clone().map(|v| serde_json::json!(v)),
            cadence_sec: req.cadence_sec,
            capital: None,
            max_daily_loss_pct: None,
            max_position_pct: None,
            max_open_positions: None,
            symbol_cooldown_sec: None,
            broker_account_ref,
            deriv_account_id: None,
            deriv_environment: None,
        };
        updated = db::platform_algo::update_bot_config(database.pool(), bot.id, &update)
            .await
            .map_err(|e| ApiError::internal(format!("update bot config failed: {e}")))?
            .ok_or_else(|| ApiError::not_found("bot not found"))?;
    }

    Ok(Json(serde_json::json!({ "ok": true, "bot": updated })))
}

#[derive(Debug, Deserialize)]
pub struct SnapshotRequest {
    pub bot_id: Option<uuid::Uuid>,
    pub venue: Option<String>,
    pub pause_on_drift: Option<bool>,
}

/// `POST /platform/algo/live/account-snapshot` - fetch venue balances and detect drift vs DB positions.
pub async fn live_account_snapshot(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<SnapshotRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    if bot.venue.eq_ignore_ascii_case("deriv") {
        let (snapshot, cached) = fetch_deriv_snapshot(&state, &bot, true)
            .await
            .map_err(|e| ApiError::internal(e))?;
        let equity = snapshot.balance + snapshot.open_pnl;
        let balances_json = serde_json::json!({
            "currency": snapshot.currency.as_deref(),
            "balance": snapshot.balance,
            "equity": equity,
            "open_pnl": snapshot.open_pnl,
            "open_stake": snapshot.open_stake,
            "account_id": snapshot.account_id.as_str(),
            "environment": snapshot.environment.as_str(),
        });
        let open_positions = db::platform_algo::list_open_positions(database.pool(), bot.id)
            .await
            .map_err(|e| ApiError::internal(format!("list open positions failed: {e}")))?;
        let venue_open_ids: HashSet<u64> = snapshot
            .open_contracts
            .iter()
            .map(|c| c.contract_id)
            .collect();
        let mut drift = Vec::new();
        for p in &open_positions {
            let contract_id = p
                .metadata
                .get("contract_id")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())));
            if let Some(cid) = contract_id {
                if !venue_open_ids.contains(&cid) {
                    drift.push(serde_json::json!({
                        "symbol": p.symbol,
                        "type": "missing_deriv_contract",
                        "contract_id": cid.to_string(),
                    }));
                }
            }
        }
        let has_drift = !drift.is_empty();
        let positions_json = serde_json::json!(&open_positions);
        let drift_json = serde_json::json!(&drift);
        let snapshot_id = db::platform_algo::insert_account_snapshot(
            database.pool(),
            bot.id,
            &bot.venue,
            balances_json.clone(),
            positions_json,
            drift_json,
            has_drift,
        )
        .await
        .map_err(|e| ApiError::internal(format!("insert snapshot failed: {e}")))?;
        let pause_on_drift = req.pause_on_drift.unwrap_or(true);
        let mut paused = false;
        if has_drift && pause_on_drift {
            let _ = db::platform_algo::update_bot_operational(
                database.pool(),
                bot.id,
                None,
                Some("paused"),
                Some(true),
            )
            .await;
            paused = true;
        }
        let _ = db::platform_algo::record_operator_action(
            database.pool(),
            Some(bot.id),
            "platform-admin",
            "account_snapshot",
            serde_json::json!({
                "has_drift": has_drift,
                "paused": paused,
                "drift_count": drift.len(),
                "venue": "deriv",
                "account_id": snapshot.account_id.as_str(),
                "environment": snapshot.environment.as_str(),
                "cached": cached,
            }),
        )
        .await;
        return Ok(Json(serde_json::json!({
            "ok": true,
            "bot_id": bot.id,
            "venue": "deriv",
            "snapshot_id": snapshot_id,
            "has_drift": has_drift,
            "paused_on_drift": paused,
            "balances": balances_json,
            "drift": drift,
            "open_contracts": snapshot.open_contracts.len(),
            "account_sync": {
                "source": "deriv_account",
                "account_id": snapshot.account_id.as_str(),
                "environment": snapshot.environment.as_str(),
                "currency": snapshot.currency.as_deref(),
                "balance": snapshot.balance,
                "equity": equity,
                "open_pnl": snapshot.open_pnl,
                "open_stake": snapshot.open_stake,
                "realized_pnl": snapshot.realized_pnl,
                "open_contracts": snapshot.open_contracts.len(),
                "closed_contracts": snapshot.closed_contracts.len(),
                "fetched_at_ns": snapshot.fetched_at_ns,
                "cached": cached,
                "warnings": snapshot.warnings.as_slice(),
            },
        })));
    }
    let creds = trading_engine::ExchangeCredentials::from_env("BINANCE")
        .map_err(|e| ApiError::internal(format!("credentials unavailable: {e}")))?;
    let base_url = trading_engine::binance_base_url();
    // Use first symbol for client; account endpoint is symbol-agnostic.
    let sym = bot.symbol_universe.as_array().and_then(|a| a.first()).and_then(|v| v.as_str()).unwrap_or("BTCUSDT");
    let rest = trading_engine::BinanceRest::new(&base_url, sym, creds);
    let balances = rest.account_balances().await.map_err(|e| ApiError::internal(format!("account snapshot failed: {e}")))?;
    let open_positions = db::platform_algo::list_open_positions(database.pool(), bot.id).await
        .map_err(|e| ApiError::internal(format!("list open positions failed: {e}")))?;

    let mut drift = Vec::new();
    for p in &open_positions {
        // For USDT-quoted spot longs, base asset should exist with >= qty (approximate).
        let base = p.symbol.to_ascii_uppercase().replace("USDT", "");
        let bal = balances.get(&base).copied().unwrap_or(0.0);
        if bal + 1e-8 < p.quantity {
            drift.push(serde_json::json!({"symbol": p.symbol, "type":"missing_base_balance", "expected_qty": p.quantity, "actual_balance": bal, "asset": base}));
        }
    }
    let has_drift = !drift.is_empty();
    let balances_json = serde_json::to_value(&balances).unwrap_or(serde_json::json!({}));
    let positions_json = serde_json::to_value(&open_positions).unwrap_or(serde_json::json!([]));
    let drift_json = serde_json::json!(drift);
    let snapshot_id = db::platform_algo::insert_account_snapshot(database.pool(), bot.id, &bot.venue, balances_json.clone(), positions_json, drift_json.clone(), has_drift).await
        .map_err(|e| ApiError::internal(format!("insert snapshot failed: {e}")))?;

    let pause_on_drift = req.pause_on_drift.unwrap_or(true);
    let mut paused = false;
    if has_drift && pause_on_drift {
        let _ = db::platform_algo::update_bot_operational(database.pool(), bot.id, None, Some("paused"), Some(true)).await;
        paused = true;
    }
    let _ = db::platform_algo::record_operator_action(database.pool(), Some(bot.id), "platform-admin", "account_snapshot", serde_json::json!({"has_drift":has_drift,"paused":paused,"drift_count":drift.len()})).await;

    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "snapshot_id": snapshot_id,
        "has_drift": has_drift,
        "paused_on_drift": paused,
        "balances": balances_json,
        "drift": drift,
    })))
}

fn platform_algo_draw_user_id() -> Option<uuid::Uuid> {
    std::env::var("PLATFORM_ALGO_DRAW_USER_ID")
        .ok()
        .and_then(|v| uuid::Uuid::parse_str(v.trim()).ok())
}

async fn platform_algo_remove_setup_drawings(
    database: &std::sync::Arc<db::Database>,
    user_id: uuid::Uuid,
    symbol: &str,
) {
    use ai_agent::{DrawingWriter, UserDrawingsSource};
    let source = crate::market_data::DbUserDrawings::new(std::sync::Arc::clone(database));
    let Ok(drawings) = source.drawings(&user_id.to_string(), symbol).await else {
        return;
    };
    for drawing in drawings {
        if drawing
            .label
            .as_deref()
            .is_some_and(|label| label.starts_with("platform-algo "))
        {
            if let Some(id) = drawing.id {
                let writer = crate::market_data::DbDrawingWriter::new(std::sync::Arc::clone(database));
                let _ = writer.delete(&user_id.to_string(), symbol, &id).await;
            }
        }
    }
}

async fn platform_algo_draw_setup(
    database: &std::sync::Arc<db::Database>,
    symbol: &str,
    side: &str,
    entry: f64,
    stop: f64,
    tp: f64,
    confidence: Option<f64>,
) {
    use ai_agent::DrawingWriter;
    let Some(user_id) = platform_algo_draw_user_id() else {
        return;
    };
    platform_algo_remove_setup_drawings(database, user_id, symbol).await;
    let writer = crate::market_data::DbDrawingWriter::new(std::sync::Arc::clone(database));
    let now_ms = crate::now_ns() as f64 / 1_000_000.0;
    let future = now_ms + 24.0 * 300.0 * 1000.0;
    let (aligned, opposite) = if side.eq_ignore_ascii_case("long") || side.eq_ignore_ascii_case("buy") {
        ("demand_zone", "supply_zone")
    } else {
        ("supply_zone", "demand_zone")
    };
    let band = (entry.abs() * 0.0005).max(entry.abs() * 0.0001).max(1e-8);
    let zones = [
        (opposite, stop, "platform-algo STOPLOSS"),
        (aligned, entry, "platform-algo ENTRY"),
        ("take_profit_zone", tp, "platform-algo TAKE PROFIT"),
    ];
    for (kind, price, label) in zones {
        if !price.is_finite() || price <= 0.0 {
            continue;
        }
        let (lo, hi) = (price - band, price + band);
        let drawing = ai_agent::user_drawings::NewAgentDrawing {
            kind: kind.into(),
            label: Some(label.into()),
            points: vec![
                ai_agent::user_drawings::AgentPoint::at(now_ms, lo),
                ai_agent::user_drawings::AgentPoint::at(future, hi),
            ],
            provenance: Some(ai_agent::user_drawings::DrawingProvenance {
                confidence: confidence.map(|c| c.clamp(0.0, 1.0)),
                reason: Some("platform-algo bot setup".into()),
            }),
        };
        if let Err(error) = writer.create(&user_id.to_string(), symbol, &drawing).await {
            tracing::warn!(%error, %symbol, "could not draw platform algo setup zone");
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct PlatformBacktestRequest {
    pub bot_id: Option<uuid::Uuid>,
    pub venue: Option<String>,
    pub symbols: Option<Vec<String>>,
    pub ladder: Option<String>,
    pub lookback_bars: Option<usize>,
    pub min_completed_candles: Option<usize>,
    pub train_fraction: Option<f64>,
    pub objective: Option<platform_algo::BacktestObjective>,
    pub candidate: Option<platform_algo::StrategyCandidate>,
}

#[derive(Debug, Deserialize)]
pub struct PlatformSearchRequest {
    pub bot_id: Option<uuid::Uuid>,
    pub venue: Option<String>,
    pub symbols: Option<Vec<String>>,
    pub ladder: Option<String>,
    pub lookback_bars: Option<usize>,
    pub min_completed_candles: Option<usize>,
    pub train_fraction: Option<f64>,
    pub objective: Option<platform_algo::BacktestObjective>,
    pub max_candidates: Option<usize>,
    pub execution: Option<platform_algo::BacktestExecutionConfig>,
    pub slave_universe: Option<Vec<String>>,
    /// Let the autonomous lab promote a qualifying result. Live bot promotion
    /// additionally requires PLATFORM_ALGO_LAB_AUTO_APPLY_LIVE=true and all
    /// existing live order gates.
    pub auto_promote_qualified: Option<bool>,
}

/// The configured LLM may choose a bounded research subset. Search generation,
/// holdout evaluation and promotion remain deterministic and validate every id.
async fn lab_controller_universe(state: &AppState, allowed: &[String]) -> Option<Vec<String>> {
    let agent = state.agent.as_ref()?;
    if allowed.len() < 4 { return None; }
    let prompt = format!(
        "You are the research controller for a systematic trading lab. Choose 8 to 24 distinct slave IDs from this allowlist for the next experiment. Return only JSON: {{\"slave_universe\":[\"id\"]}}. Do not suggest trade actions, risk changes, or claim profitability. Allowlist: {}",
        serde_json::to_string(allowed).ok()?
    );
    let request = ai_agent::llm_client::LlmRequest {
        system: Some("Research orchestration only. The deterministic backtester and chronological holdout decide whether a candidate is retained. Never claim an edge from in-sample results.".into()),
        messages: vec![ai_agent::llm_client::Message::user(prompt)],
        tools: Vec::new(),
        tool_choice: None,
        max_tokens: 512,
        temperature: 0.0,
    };
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(8), agent.llm().complete(request),
    ).await.ok()?.ok()?;
    let text = response.text();
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    let parsed: serde_json::Value = serde_json::from_str(&text[start..=end]).ok()?;
    let requested = parsed.get("slave_universe")?.as_array()?;
    let allow: HashSet<&str> = allowed.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    let selected: Vec<String> = requested.iter().filter_map(serde_json::Value::as_str)
        .filter(|id| allow.contains(id) && seen.insert((*id).to_string()))
        .map(str::to_string).collect();
    (selected.len() >= 4).then_some(selected)
}

/// Shared promotion gate for every automatic lab deployment.
pub(crate) async fn ensure_promotion_allowed(
    database: &db::Database,
    bot: &db::platform_algo::PlatformAlgoBotRow,
) -> Result<(), String> {
    if bot.status != "active" || bot.kill_switch {
        return Err("automatic promotion requires an active bot with its kill switch clear".into());
    }
    if bot.mode == "live" {
        if std::env::var("PLATFORM_ALGO_LAB_AUTO_APPLY_LIVE").ok().as_deref() != Some("true") {
            return Err("live auto-promotion is disabled by PLATFORM_ALGO_LAB_AUTO_APPLY_LIVE".into());
        }
        let arm = db::platform_algo::get_live_arm(database.pool(), bot.id).await
            .map_err(|e| format!("could not read live arm: {e}"))?
            .map(|a| platform_algo::live::LiveArmState {
                bot_id: a.bot_id.to_string(), armed: a.armed, dry_run: a.dry_run,
                expires_at_ns: a.expires_at, max_notional_usd: a.max_notional_usd,
                max_orders_per_run: a.max_orders_per_run.max(0) as u32, reason: a.reason,
            });
        let gate = platform_algo::live::evaluate_live_gates(
            &platform_algo::live::LiveGateConfig::from_env(), arm.as_ref(), true,
            &bot.venue, chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
            bot.capital * (bot.max_position_pct / 100.0), 0,
        );
        if !gate.allow_live_send {
            return Err(format!("live auto-promotion blocked by live gates: {}", gate.reasons.join("; ")));
        }
    } else if bot.mode != "paper" {
        return Err("unsupported bot execution mode".into());
    }
    Ok(())
}

async fn apply_lab_candidate(
    database: &db::Database,
    bot: &db::platform_algo::PlatformAlgoBotRow,
    candidate: &platform_algo::StrategyCandidate,
    report: &platform_algo::BacktestReport,
) -> Result<(), String> {
    ensure_promotion_allowed(database, bot).await?;
    let mut specs = config_from_row(bot, symbols_from_json(&bot.symbol_universe).unwrap_or_default()).slaves;
    let selected: HashSet<&str> = candidate.slave_ids.iter().map(String::as_str).collect();
    if selected.is_empty() || selected.iter().any(|id| !specs.iter().any(|spec| spec.id.as_str() == *id)) {
        return Err("candidate contains an empty or unknown slave selection".into());
    }
    for spec in &mut specs {
        // Lab strategies are owned by the lab table (promoted/retired), not by
        // the search candidate, so a search promotion must never switch them off.
        if spec.id.starts_with(platform_algo::adapters::dynamic::ID_PREFIX) {
            continue;
        }
        spec.enabled = selected.contains(spec.id.as_str());
    }
    let updated = db::platform_algo::apply_strategy_candidate(
        database.pool(), bot.id,
        Some(serde_json::to_value(&specs).map_err(|e| e.to_string())?),
        Some(serde_json::to_value(&candidate.fusion).map_err(|e| e.to_string())?),
        None, None, None, None, None, None,
    ).await.map_err(|e| e.to_string())?;
    if !updated { return Err("platform bot disappeared before candidate promotion".into()); }
    let details = serde_json::json!({
        "candidate": candidate,
        "train": &report.train,
        "holdout": &report.holdout,
        "combined": &report.combined,
        "promotion": if bot.mode == "live" { "live_gates_passed_holdout_pass" } else { "paper_holdout_pass" },
    });
    db::platform_algo::record_operator_action(
        database.pool(), Some(bot.id), "platform-auto-lab",
        if bot.mode == "live" { "live_candidate_promoted" } else { "paper_candidate_promoted" }, details,
    ).await.map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) async fn load_backtest_series(
    state: &AppState,
    symbols: &[String],
    ladder: &[Timeframe],
    lookback_bars: usize,
) -> Result<HashMap<String, Vec<(Timeframe, Vec<Candle>)>>, ApiError> {
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let mut out = HashMap::new();
    for symbol in symbols {
        let mut series = Vec::new();
        for tf in ladder {
            let tf_nanos = tf.nanos();
            let from_ns = now_ns.saturating_sub(tf_nanos.saturating_mul(lookback_bars as i64 + 10));
            let window = state
                .windows
                .candles(symbol, *tf, from_ns, now_ns)
                .await
                .map_err(|e| {
                    ApiError::internal(format!(
                        "load candles failed for {symbol} {}: {e}",
                        timeframe_label(*tf)
                    ))
                })?;
            series.push((*tf, window.candles));
        }
        for tf in analytics_core::apa::SOURCE_TIMEFRAMES.iter().copied().chain([Timeframe::H2]) {
            if series.iter().any(|(existing, _)| *existing == tf) { continue; }
            let bars = if tf == Timeframe::W1 { 120 } else { lookback_bars.clamp(120, 500) };
            let from = now_ns.saturating_sub(tf.nanos().saturating_mul(bars as i64 + 10));
            if let Ok(window) = state.windows.candles_capped(symbol, tf, from, now_ns, bars).await {
                series.push((tf, window.candles));
            }
        }
        out.insert(symbol.clone(), series);
    }
    Ok(out)
}

pub(crate) fn resolve_backtest_symbols(
    bot: &db::platform_algo::PlatformAlgoBotRow,
    req_symbols: Option<Vec<String>>,
) -> Result<Vec<String>, ApiError> {
    let symbols = req_symbols
        .or_else(|| symbols_from_json(&bot.symbol_universe))
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_uppercase())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if symbols.is_empty() {
        return Err(ApiError::bad_request("INVALID_SYMBOLS", "no symbols provided and bot has no watchlist"));
    }
    if symbols.len() > max_symbols_per_run() {
        return Err(ApiError::bad_request(
            "TOO_MANY_SYMBOLS",
            format!("backtest requested {} symbols; limit is {}", symbols.len(), max_symbols_per_run()),
        ));
    }
    Ok(symbols)
}

pub(crate) fn resolve_backtest_ladder(bot: &db::platform_algo::PlatformAlgoBotRow, req: Option<String>) -> Result<Vec<Timeframe>, ApiError> {
    let ladder_str = req.or_else(|| ladder_from_json(&bot.ladder)).unwrap_or_else(|| "4h,1h,15m,5m".to_string());
    parse_ladder(&ladder_str)
}

#[derive(Debug, Deserialize)]
pub struct EdgeResearchRequest {
    pub bot_id: Option<uuid::Uuid>,
    pub venue: Option<String>,
    pub symbols: Option<Vec<String>>,
    pub question: Option<String>,
    pub lookback: Option<usize>,
    pub auto_apply_symbols: Option<bool>,
}

fn summarize_series(symbol: &str, series: &[(Timeframe, Vec<Candle>)]) -> serde_json::Value {
    let mut out = Vec::new();
    for (tf, candles) in series {
        if candles.is_empty() { continue; }
        let closes: Vec<f64> = candles.iter().map(|c| c.close).filter(|v| v.is_finite() && *v > 0.0).collect();
        if closes.len() < 5 { continue; }
        let first = *closes.first().unwrap_or(&0.0);
        let last = *closes.last().unwrap_or(&0.0);
        let ret_pct = if first > 0.0 { (last - first) / first * 100.0 } else { 0.0 };
        let mean = closes.iter().sum::<f64>() / closes.len() as f64;
        let var = closes.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / closes.len() as f64;
        let vol_pct = if mean > 0.0 { var.sqrt() / mean * 100.0 } else { 0.0 };
        let mut rises = 0usize;
        let mut falls = 0usize;
        for pair in closes.windows(2) {
            if pair[1] > pair[0] { rises += 1; } else if pair[1] < pair[0] { falls += 1; }
        }
        let trend = if ret_pct > 0.5 && rises > falls { "up" } else if ret_pct < -0.5 && falls > rises { "down" } else { "range" };
        out.push(serde_json::json!({
            "timeframe": timeframe_label(*tf),
            "bars": closes.len(),
            "last_close": last,
            "return_pct": ret_pct,
            "volatility_pct": vol_pct,
            "rise_bars": rises,
            "fall_bars": falls,
            "trend": trend,
        }));
    }
    serde_json::json!({"symbol": symbol, "timeframes": out})
}

fn simple_url_encode(input: &str) -> String {
    let mut out = String::new();
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

pub(crate) async fn web_search_snippets(query: &str, limit: usize) -> Vec<String> {
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(8)).build();
    let Ok(client) = client else { return Vec::new(); };
    let url = format!("https://duckduckgo.com/html/?q={}", simple_url_encode(query));
    let resp = client.get(url)
        .header("User-Agent", "Mozilla/5.0 (compatible; QuanteraBot/1.0)")
        .send().await;
    let Ok(resp) = resp else { return Vec::new(); };
    let Ok(body) = resp.text().await else { return Vec::new(); };
    // Very small HTML scrape: pull result__a text and result__snippet text.
    let mut snippets = Vec::new();
    for chunk in body.split("result__snippet").skip(1).take(limit) {
        let text = chunk
            .split('>').nth(1).unwrap_or("")
            .split('<').next().unwrap_or("")
            .replace("&amp;", "&")
            .replace("&quot;", "\"")
            .replace("&#x27;", "'")
            .replace("&nbsp;", " ")
            .trim()
            .to_string();
        if text.len() > 20 {
            snippets.push(text.chars().take(220).collect());
        }
    }
    if snippets.is_empty() {
        for chunk in body.split("result__a").skip(1).take(limit) {
            let text = chunk.split('>').nth(1).unwrap_or("").split('<').next().unwrap_or("").trim().replace("&amp;", "&");
            if text.len() > 10 { snippets.push(text.chars().take(160).collect()); }
        }
    }
    snippets
}

#[derive(Debug, Deserialize)]
pub struct DerivCloseRequest {
    pub bot_id: Option<uuid::Uuid>,
    pub venue: Option<String>,
    pub contract_id: u64,
    pub stake: Option<f64>,
}

/// `POST /platform/algo/deriv/close` - manually close a Deriv contract for the active platform bot.
pub async fn deriv_close_contract(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<DerivCloseRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    if !bot.venue.eq_ignore_ascii_case("deriv") {
        return Err(ApiError::bad_request("NOT_DERIV_BOT", "selected bot is not a Deriv bot"));
    }
    let result = close_deriv_contract(
        &state,
        bot.deriv_account_id.as_deref(),
        bot.deriv_environment.as_deref(),
        bot.broker_account_ref.as_deref(),
        req.contract_id,
        req.stake.unwrap_or(0.0),
    )
    .await
    .map_err(|e| ApiError::bad_request("DERIV_CLOSE_FAILED", e))?;
    invalidate_deriv_snapshot_cache(&bot);
    notify_platform_algo_telegram(format!(
        "Platform algo manual close\nbot={} {}\ncontract_id={} sold_for={}",
        bot.name,
        bot.venue,
        req.contract_id,
        result.venue_response.get("sold_for").and_then(|v| v.as_f64()).unwrap_or(0.0)
    ));
    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "contract_id": req.contract_id,
        "result": {
            "status": result.status,
            "venue_order_id": result.venue_order_id,
            "filled_at_ns": result.filled_at_ns,
            "deriv_account_id": result.deriv_account_id,
            "deriv_environment": result.deriv_environment,
            "venue_response": result.venue_response,
        }
    })))
}

/// `POST /platform/algo/edge-research` - LLM-assisted edge/strategy research.
/// Uses local market stats + best-effort web snippets; does NOT place trades.
pub async fn edge_research(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<EdgeResearchRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    let mut symbols = req.symbols.clone()
        .or_else(|| symbols_from_json(&bot.symbol_universe))
        .unwrap_or_else(|| if bot.venue.eq_ignore_ascii_case("deriv") { default_deriv_symbols() } else { vec!["BTCUSDT".into(),"ETHUSDT".into(),"SOLUSDT".into()] });
    symbols = symbols.into_iter().map(|s| { let t=s.trim(); if t.contains(':') { t.to_string() } else { t.to_uppercase() } }).filter(|s| !s.is_empty()).collect();
    symbols.truncate(8);
    if symbols.is_empty() { return Err(ApiError::bad_request("INVALID_SYMBOLS", "no symbols to research")); }

    let lookback = req.lookback.unwrap_or(200).clamp(60, 500);
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let ladder = parse_ladder(&ladder_from_json(&bot.ladder).unwrap_or_else(|| "4h,1h,15m,5m".to_string()))?;
    let mut snapshots = Vec::new();
    for symbol in &symbols {
        match load_series(&state, symbol, &ladder, lookback, now_ns).await {
            Ok(series) => snapshots.push(summarize_series(symbol, &series)),
            Err(e) => snapshots.push(serde_json::json!({"symbol": symbol, "error": e.message()})),
        }
    }

    let mut web_notes = Vec::new();
    for symbol in symbols.iter().take(3) {
        let query = format!("{} trading behavior volatility strategy edge", symbol);
        let snippets = web_search_snippets(&query, 3).await;
        web_notes.push(serde_json::json!({"symbol": symbol, "query": query, "snippets": snippets}));
    }

    let question = req.question.clone().unwrap_or_else(|| "Find the best edge strategy for these symbols. Prefer robust, low-overfit rules. Suggest which symbol to focus on and which search settings to run.".to_string());
    let prompt = format!(
        "You are the platform algo research assistant. Do NOT place trades. Use the local market stats and web snippets to propose practical edge-finding strategy research.\n\
Return STRICT JSON with keys: focus_symbol, why, market_behavior, edge_hypotheses (array of {{name, rationale, setup, invalidation, timeframe_bias}}), search_plan {{symbols, ladder, lookback_bars, max_candidates, objective}}, risk_notes (array), telegram_summary (string <= 700 chars).\n\
Bot venue: {}\nSymbols: {}\nQuestion: {}\nLocal stats JSON:\n{}\nWeb snippets JSON:\n{}\n",
        bot.venue,
        symbols.join(","),
        question,
        serde_json::to_string(&snapshots).unwrap_or_else(|_| "[]".into()),
        serde_json::to_string(&web_notes).unwrap_or_else(|_| "[]".into()),
    );

    let mut llm_json = None;
    let mut llm_error = None;
    if let Some(agent) = state.agent.as_ref() {
        let request = ai_agent::llm_client::LlmRequest {
            system: Some("You are a careful trading research assistant. Output strict JSON only.".to_string()),
            messages: vec![ai_agent::llm_client::Message::user(prompt)],
            tools: vec![],
            tool_choice: None,
            max_tokens: 1400,
            temperature: 0.2,
        };
        match tokio::time::timeout(std::time::Duration::from_secs(20), agent.llm().complete(request)).await {
            Ok(Ok(response)) => {
                let text = response.text();
                let parsed = serde_json::from_str::<serde_json::Value>(&text)
                    .or_else(|_| {
                        let start = text.find('{');
                        let end = text.rfind('}');
                        match (start, end) {
                            (Some(s), Some(e)) if e > s => serde_json::from_str(&text[s..=e]),
                            _ => Err(serde_json::Error::io(std::io::Error::new(std::io::ErrorKind::InvalidData, "no json")))
                        }
                    });
                match parsed { Ok(v) => llm_json = Some(v), Err(e) => llm_error = Some(format!("LLM returned non-JSON: {e}")) }
            }
            Ok(Err(e)) => llm_error = Some(format!("LLM error: {e}")),
            Err(_) => llm_error = Some("LLM timeout".to_string()),
        }
    } else {
        llm_error = Some("AI agent/LLM not configured".to_string());
    }

    let selected_symbols = llm_json.as_ref()
        .and_then(|v| v.get("search_plan").and_then(|p| p.get("symbols")).and_then(|s| s.as_array()))
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).filter(|s| symbols.iter().any(|x| x.eq_ignore_ascii_case(s))).collect::<Vec<_>>())
        .filter(|v| !v.is_empty());
    let mut applied_symbols = None;
    if req.auto_apply_symbols.unwrap_or(false) {
        if let Some(new_symbols) = selected_symbols.clone() {
            let update = db::platform_algo::PlatformBotConfigUpdate {
                slaves: None,
                symbol_universe: Some(serde_json::json!(new_symbols)),
                ladder: None,
                cadence_sec: None,
                capital: None,
                max_daily_loss_pct: None,
                max_position_pct: None,
                max_open_positions: None,
                symbol_cooldown_sec: None,
                broker_account_ref: None,
                deriv_account_id: None,
                deriv_environment: None,
            };
            if let Ok(Some(updated)) = db::platform_algo::update_bot_config(database.pool(), bot.id, &update).await {
                applied_symbols = symbols_from_json(&updated.symbol_universe);
            }
        }
    }

    let tg = llm_json.as_ref().and_then(|v| v.get("telegram_summary").and_then(|s| s.as_str()))
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("Edge research completed for {}. Focus: {}", symbols.join(","), llm_json.as_ref().and_then(|v| v.get("focus_symbol")).and_then(|s| s.as_str()).unwrap_or("n/a")));
    notify_platform_algo_telegram(format!("Platform algo edge research\nbot={} {}\n{}", bot.name, bot.venue, tg));

    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "venue": bot.venue,
        "symbols": symbols,
        "local_stats": snapshots,
        "web_notes": web_notes,
        "llm_error": llm_error,
        "research": llm_json,
        "selected_symbols": selected_symbols,
        "applied_symbols": applied_symbols,
        "note": "Research only. No live orders were placed. Use backtest/search before enabling execution.",
    })))
}

/// `POST /platform/algo/backtest` - deterministic paper-only backtest for one candidate.
pub async fn backtest(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<PlatformBacktestRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    let symbols = resolve_backtest_symbols(&bot, req.symbols)?;
    let ladder = resolve_backtest_ladder(&bot, req.ladder)?;
    let lookback_bars = req.lookback_bars.unwrap_or(500).clamp(60, 5000);
    let series = load_backtest_series(&state, &symbols, &ladder, lookback_bars).await?;
    let candidate = req.candidate.unwrap_or_else(|| platform_algo::StrategyCandidate {
        name: "current_bot_config".to_string(),
        slave_ids: bot
            .slaves
            .as_array()
            .map(|arr| arr.iter().filter_map(|v| v.get("id").and_then(|x| x.as_str()).map(|s| s.to_string())).collect())
            .unwrap_or_else(|| platform_algo::config::default_v1_slaves().into_iter().map(|s| s.id).collect()),
        fusion: platform_algo::FusionPolicy::default(),
        execution: platform_algo::BacktestExecutionConfig {
            capital: if bot.capital > 0.0 { bot.capital } else { env_paper_capital() },
            execution: exec_config_from_env(),
            risk: platform_algo::RiskLimits {
                max_daily_loss_pct: bot.max_daily_loss_pct,
                max_position_pct: bot.max_position_pct,
                max_open_positions: bot.max_open_positions.max(1) as u32,
                symbol_cooldown_sec: bot.symbol_cooldown_sec.max(0) as u64,
                require_data_quality: true,
            },
        },
    });
    let request = platform_algo::BacktestRequest {
        symbols: symbols.clone(),
        ladder: ladder.iter().map(|tf| timeframe_label(*tf).to_string()).collect(),
        min_completed_candles: req.min_completed_candles.unwrap_or(30).clamp(5, 500),
        train_fraction: req.train_fraction.unwrap_or(0.7),
        objective: req.objective.unwrap_or_default(),
        candidate,
    };
    let report = tokio::task::spawn_blocking(move || platform_algo::run_backtest(&request, &series))
        .await
        .map_err(|e| ApiError::internal(format!("backtest worker failed: {e}")))?
        .map_err(|e| ApiError::bad_request("BACKTEST_FAILED", e))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "venue": bot.venue,
        "lookback_bars": lookback_bars,
        "report": report,
    })))
}

/// In-memory state of one running or finished edge-search job.
///
/// No database row is needed: an operator search is short-lived and the job is
/// discarded after 30 minutes.
#[derive(Debug, Clone)]
struct SearchJobState {
    id: String,
    status: &'static str,
    phase: &'static str,
    done: usize,
    total: usize,
    started_at_ns: i64,
    finished_at_ns: Option<i64>,
    error: Option<String>,
    result: Option<serde_json::Value>,
    cancel: bool,
}

type SearchJobHandle = Arc<StdMutex<SearchJobState>>;

static SEARCH_JOBS: LazyLock<StdMutex<HashMap<String, SearchJobHandle>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

fn search_job_now_ns() -> i64 {
    chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
}

fn lock_search_job(job: &SearchJobHandle) -> std::sync::MutexGuard<'_, SearchJobState> {
    job.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn search_job_json(state: &SearchJobState) -> serde_json::Value {
    serde_json::json!({
        "ok": state.status == "ok",
        "job_id": state.id,
        "status": state.status,
        "phase": state.phase,
        "done": state.done,
        "total": state.total,
        "started_at_ns": state.started_at_ns,
        "finished_at_ns": state.finished_at_ns,
        "error": state.error,
        "result": state.result,
    })
}

/// `POST /platform/algo/backtest/search` - start a deterministic search over
/// slave/setting candidates in the background.
///
/// The search can take a while (slave reports are computed for every decision
/// point first). It returns a `job_id` immediately; poll
/// `GET /platform/algo/backtest/search/{job_id}` for progress and the result,
/// or `POST /platform/algo/backtest/search/{job_id}/cancel` to stop it.
pub async fn backtest_search(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<PlatformSearchRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;
    let symbols = resolve_backtest_symbols(&bot, req.symbols)?;
    let ladder = resolve_backtest_ladder(&bot, req.ladder)?;
    let lookback_bars = req.lookback_bars.unwrap_or(500).clamp(60, 5000);
    let auto_promote_qualified = req.auto_promote_qualified.unwrap_or(false);
    let (lab_universe, allowed_universe) = if auto_promote_qualified && req.slave_universe.is_none() {
        let allowed = config_from_row(&bot, symbols_from_json(&bot.symbol_universe).unwrap_or_default())
            .slaves.into_iter().map(|spec| spec.id).collect::<Vec<_>>();
        (lab_controller_universe(&state, &allowed).await, Some(allowed))
    } else { (None, None) };
    let lab_controller = if lab_universe.is_some() { "llm" } else { "deterministic_fallback" };
    // Keep every registered slave in the search universe. The model-selected
    // focus is first, so bounded candidate generation explores its solos first
    // while still measuring the all-slaves candidate and other families.
    let prioritized_universe = allowed_universe.map(|allowed| {
        let mut ids = lab_universe.unwrap_or_default();
        for id in allowed { if !ids.contains(&id) { ids.push(id); } }
        ids
    });
    let request = platform_algo::SearchRequest {
        symbols: symbols.clone(),
        ladder: ladder.iter().map(|tf| timeframe_label(*tf).to_string()).collect(),
        min_completed_candles: req.min_completed_candles.unwrap_or(30).clamp(5, 500),
        train_fraction: req.train_fraction.unwrap_or(0.7),
        objective: req.objective.unwrap_or_default(),
        max_candidates: req.max_candidates.unwrap_or(24).clamp(1, 60),
        execution: req.execution.unwrap_or(platform_algo::BacktestExecutionConfig {
            capital: if bot.capital > 0.0 { bot.capital } else { env_paper_capital() },
            execution: exec_config_from_env(),
            risk: platform_algo::RiskLimits {
                max_daily_loss_pct: bot.max_daily_loss_pct,
                max_position_pct: bot.max_position_pct,
                max_open_positions: bot.max_open_positions.max(1) as u32,
                symbol_cooldown_sec: bot.symbol_cooldown_sec.max(0) as u64,
                require_data_quality: true,
            },
        }),
        slave_universe: req.slave_universe.or(prioritized_universe),
    };

    let job_id = uuid::Uuid::new_v4().to_string();
    let started_at_ns = search_job_now_ns();
    let job: SearchJobHandle = Arc::new(StdMutex::new(SearchJobState {
        id: job_id.clone(),
        status: "running",
        phase: "loading_candles",
        done: 0,
        total: 0,
        started_at_ns,
        finished_at_ns: None,
        error: None,
        result: None,
        cancel: false,
    }));
    {
        let mut jobs = SEARCH_JOBS.lock().unwrap_or_else(|p| p.into_inner());
        let cutoff = started_at_ns - 30 * 60 * 1_000_000_000;
        jobs.retain(|_, handle| {
            let guard = lock_search_job(handle);
            guard.status == "running" || guard.started_at_ns >= cutoff
        });
        jobs.insert(job_id.clone(), Arc::clone(&job));
    }

    let bot_id = bot.id;
    let venue = bot.venue.clone();
    let task_state = state.clone();
    let task_database = Arc::clone(&database);
    let task_job = Arc::clone(&job);
    tokio::spawn(async move {
        let loaded = load_backtest_series(&task_state, &symbols, &ladder, lookback_bars).await;
        let series = match loaded {
            Ok(series) => series,
            Err(error) => {
                let mut guard = lock_search_job(&task_job);
                guard.status = "error";
                guard.error = Some(error.message().to_string());
                guard.finished_at_ns = Some(search_job_now_ns());
                return;
            }
        };
        {
            let mut guard = lock_search_job(&task_job);
            if guard.cancel {
                guard.status = "cancelled";
                guard.error = Some("Search cancelled.".to_string());
                guard.finished_at_ns = Some(search_job_now_ns());
                return;
            }
            guard.phase = "preparing_reports";
            guard.done = 0;
            guard.total = 0;
        }
        let progress_job = Arc::clone(&task_job);
        let worker = tokio::task::spawn_blocking(move || {
            platform_algo::run_search_with_progress(&request, &series, &mut |phase, done, total| {
                let mut guard = lock_search_job(&progress_job);
                if guard.cancel {
                    return false;
                }
                guard.phase = phase;
                guard.done = done;
                guard.total = total;
                true
            })
        })
        .await;
        match worker {
            Ok(Ok(report)) => {
                let min_trades = std::env::var("PLATFORM_ALGO_LAB_MIN_HOLDOUT_TRADES")
                    .ok().and_then(|v| v.parse::<u64>().ok()).filter(|v| *v >= 1).unwrap_or(10);
                let max_drawdown = std::env::var("PLATFORM_ALGO_LAB_MAX_HOLDOUT_DRAWDOWN_PCT")
                    .ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite() && *v > 0.0).unwrap_or(20.0);
                let qualifying = auto_promote_qualified.then(|| report.ranked.iter().find(|r| {
                    r.holdout.closed_trades >= min_trades
                        && r.holdout.net_return_pct > 0.0
                        && r.holdout.max_drawdown_pct <= max_drawdown
                        && r.combined.net_return_pct > 0.0
                })).flatten();
                let promotion = if let Some(candidate_report) = qualifying {
                    match db::platform_algo::get_bot(task_database.pool(), bot_id).await {
                        Ok(Some(current)) => match apply_lab_candidate(&task_database, &current, &candidate_report.candidate, candidate_report).await {
                            Ok(()) => {
                                let target = if current.mode == "live" { "live" } else { "paper" };
                                let note = format!("{target} edge candidate promoted: {} · holdout {:+.2}% · {} trades · drawdown {:.2}%", candidate_report.candidate.name, candidate_report.holdout.net_return_pct, candidate_report.holdout.closed_trades, candidate_report.holdout.max_drawdown_pct);
                                notify_platform_algo_telegram(format!("Platform algo lab\n{note}"));
                                Some(serde_json::json!({"status":format!("promoted_to_{target}"),"candidate":candidate_report.candidate.name,"holdout_net_return_pct":candidate_report.holdout.net_return_pct,"holdout_trades":candidate_report.holdout.closed_trades,"holdout_max_drawdown_pct":candidate_report.holdout.max_drawdown_pct}))
                            }
                            Err(error) => Some(serde_json::json!({"status":"not_promoted","reason":error})),
                        },
                        Ok(None) => Some(serde_json::json!({"status":"not_promoted","reason":"platform bot no longer exists"})),
                        Err(error) => Some(serde_json::json!({"status":"not_promoted","reason":format!("bot reload failed: {error}")})),
                    }
                } else if auto_promote_qualified {
                    Some(serde_json::json!({"status":"no_candidate_passed_holdout","minimum_holdout_trades":min_trades,"maximum_holdout_drawdown_pct":max_drawdown}))
                } else { None };
                let best = report.ranked.first().map(|r| serde_json::json!({
                    "name": r.candidate.name,
                    "objective_score": r.combined.objective_score,
                    "net_return_pct": r.combined.net_return_pct,
                    "max_drawdown_pct": r.combined.max_drawdown_pct,
                    "win_rate_pct": r.combined.win_rate_pct,
                    "trades": r.combined.closed_trades,
                    "train_objective_score": r.train.objective_score,
                    "holdout_objective_score": r.holdout.objective_score,
                    "slave_ids": r.candidate.slave_ids,
                    "fusion": r.candidate.fusion,
                    "execution": r.candidate.execution,
                }));
                let tg_best = report.ranked.first().map(|r| {
                    format!(
                        "best={} ret={:+.2}% dd={:.2}% wr={:.1}% trades={} slaves={}",
                        r.candidate.name,
                        r.combined.net_return_pct,
                        r.combined.max_drawdown_pct,
                        r.combined.win_rate_pct,
                        r.combined.closed_trades,
                        r.candidate.slave_ids.join(",")
                    )
                }).unwrap_or_else(|| "best=none".to_string());
                notify_platform_algo_telegram(format!(
                    "Platform algo edge search done\nvenue={} bot={}\nevaluated={} lookback={}\n{}\ncontroller={} promotion={}",
                    venue,
                    bot_id,
                    report.evaluated,
                    lookback_bars,
                    tg_best,
                    lab_controller,
                    promotion.as_ref().and_then(|p| p.get("status")).and_then(|v| v.as_str()).unwrap_or("none")
                ));
                let mut guard = lock_search_job(&task_job);
                guard.finished_at_ns = Some(search_job_now_ns());
                guard.status = "ok";
                guard.phase = "done";
                guard.result = Some(serde_json::json!({
                    "ok": true,
                    "bot_id": bot_id,
                    "venue": venue,
                    "lookback_bars": lookback_bars,
                    "evaluated": report.evaluated,
                    "warnings": report.warnings,
                    "best": best,
                    "lab_controller": lab_controller,
                    "promotion": promotion,
                    "ranked": report.ranked.into_iter().take(20).collect::<Vec<_>>(),
                }));
            }
            Ok(Err(message)) => {
                let mut guard = lock_search_job(&task_job);
                guard.finished_at_ns = Some(search_job_now_ns());
                if message.contains("cancelled") {
                    guard.status = "cancelled";
                    guard.error = Some("Search cancelled.".to_string());
                } else {
                    guard.status = "error";
                    guard.error = Some(message);
                }
            }
            Err(join_error) => {
                let mut guard = lock_search_job(&task_job);
                guard.finished_at_ns = Some(search_job_now_ns());
                guard.status = "error";
                guard.error = Some(format!("search worker failed: {join_error}"));
            }
        }
    });

    Ok(Json(serde_json::json!({
        "ok": true,
        "job_id": job_id,
        "status": "running",
        "started_at_ns": started_at_ns,
    })))
}

/// `GET /platform/algo/backtest/search/{job_id}` - progress and result of a search job.
pub async fn backtest_search_status(
    State(_state): State<AppState>,
    _admin: PlatformAdmin,
    Path(job_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let handle = {
        let jobs = SEARCH_JOBS.lock().unwrap_or_else(|p| p.into_inner());
        jobs.get(&job_id).cloned()
    };
    let Some(handle) = handle else {
        return Err(ApiError::not_found(format!(
            "search job {job_id} was not found (it may have expired)"
        )));
    };
    let guard = lock_search_job(&handle);
    Ok(Json(search_job_json(&guard)))
}

/// `POST /platform/algo/backtest/search/{job_id}/cancel` - ask a running search to stop.
pub async fn backtest_search_cancel(
    State(_state): State<AppState>,
    _admin: PlatformAdmin,
    Path(job_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let handle = {
        let jobs = SEARCH_JOBS.lock().unwrap_or_else(|p| p.into_inner());
        jobs.get(&job_id).cloned()
    };
    let Some(handle) = handle else {
        return Err(ApiError::not_found(format!("search job {job_id} was not found")));
    };
    {
        let mut guard = lock_search_job(&handle);
        if guard.status == "running" {
            guard.cancel = true;
        }
    }
    let guard = lock_search_job(&handle);
    Ok(Json(search_job_json(&guard)))
}

#[derive(Debug, Deserialize)]
pub struct PlatformApplyCandidateRequest {
    pub bot_id: Option<uuid::Uuid>,
    pub venue: Option<String>,
    pub candidate: platform_algo::StrategyCandidate,
    /// When true, also apply execution/risk capital settings from candidate.
    pub apply_execution: Option<bool>,
}

/// `POST /platform/algo/backtest/apply` - apply a searched candidate to the platform bot config.
/// This only updates platform bot config; it never arms live trading or sends orders.
pub async fn backtest_apply(
    State(state): State<AppState>,
    _admin: PlatformAdmin,
    Json(req): Json<PlatformApplyCandidateRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let database = require_db(&state)?;
    let bot = resolve_bot(&database, req.bot_id, req.venue.as_deref()).await?;

    let mut slave_specs = config_from_row(&bot, symbols_from_json(&bot.symbol_universe).unwrap_or_default()).slaves;
    let selected: std::collections::HashSet<String> = req.candidate.slave_ids.iter().cloned().collect();
    if selected.is_empty() {
        return Err(ApiError::bad_request("INVALID_CANDIDATE", "candidate.slave_ids is empty"));
    }
    // Keep known slaves, toggle enabled/vote eligibility by selection; add unknown IDs as voting model slaves.
    for spec in &mut slave_specs {
        let on = selected.contains(&spec.id);
        spec.enabled = on;
        if !on {
            // keep vote_eligible as configured false for context slaves; no-op
        }
    }
    for id in &selected {
        if !slave_specs.iter().any(|s| &s.id == id) {
            slave_specs.push(platform_algo::SlaveSpec {
                id: id.clone(),
                kind: if id.starts_with("concept_") { platform_algo::SlaveKind::Concept } else if id.starts_with("orderflow_") || id.starts_with("liquidity_") { platform_algo::SlaveKind::Orderflow } else if id.starts_with("scanner_") { platform_algo::SlaveKind::Setup } else { platform_algo::SlaveKind::Model },
                enabled: true,
                vote_eligible: true,
                timeout_ms: 10_000,
            });
        }
    }
    let slaves_json = serde_json::to_value(&slave_specs).map_err(|e| ApiError::internal(format!("serialize slaves: {e}")))?;
    let fusion_json = serde_json::to_value(&req.candidate.fusion).map_err(|e| ApiError::internal(format!("serialize fusion: {e}")))?;
    let apply_execution = req.apply_execution.unwrap_or(false);
    let (execution_json, capital, max_daily_loss_pct, max_position_pct, max_open_positions, symbol_cooldown_sec) = if apply_execution {
        (
            Some(serde_json::to_value(&req.candidate.execution).map_err(|e| ApiError::internal(format!("serialize execution: {e}")))?),
            Some(req.candidate.execution.capital),
            Some(req.candidate.execution.risk.max_daily_loss_pct),
            Some(req.candidate.execution.risk.max_position_pct),
            Some(req.candidate.execution.risk.max_open_positions as i32),
            Some(req.candidate.execution.risk.symbol_cooldown_sec as i32),
        )
    } else {
        (None, None, None, None, None, None)
    };

    let updated = db::platform_algo::apply_strategy_candidate(
        database.pool(),
        bot.id,
        Some(slaves_json),
        Some(fusion_json),
        execution_json,
        max_daily_loss_pct,
        max_position_pct,
        max_open_positions,
        symbol_cooldown_sec,
        capital,
    )
    .await
    .map_err(|e| ApiError::internal(format!("apply strategy candidate failed: {e}")))?;
    if !updated {
        return Err(ApiError::not_found(format!("platform bot {} not found", bot.id)));
    }

    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": bot.id,
        "applied": {
            "name": req.candidate.name,
            "slave_ids": req.candidate.slave_ids,
            "fusion": req.candidate.fusion,
            "apply_execution": apply_execution,
        },
        "note": "Candidate applied to platform bot config (slaves/fusion and optional execution/risk). Live trading remains gated by existing live arm/dry-run controls."
    })))
}

#[path = "platform_algo_jobs.rs"]
pub mod jobs;

/// Collect optional research inputs without delaying a decision indefinitely.
/// Missing feeds remain unavailable to their respective slaves.
async fn load_research(
    state: &AppState, symbol: &str, ladder: &[Timeframe], series: &[(Timeframe, Vec<Candle>)], as_of_ns: i64,
) -> platform_algo::runner::ResearchInputs {
    let mut books: Vec<_> = state.windows.live().book_history(symbol).into_iter()
        .filter(|b| b.timestamp <= as_of_ns).collect();
    books.sort_by_key(|b| b.timestamp);
    books.dedup_by_key(|b| b.timestamp);
    let cross = async {
        let Some(tf) = ladder.last().copied() else { return Vec::new(); };
        let reference = if symbol.eq_ignore_ascii_case("BTCUSDT") { "ETHUSDT" } else { "BTCUSDT" };
        let from = as_of_ns.saturating_sub(tf.nanos().saturating_mul(202));
        match state.windows.candles_capped(reference, tf, from, as_of_ns, 202).await {
            Ok(window) => vec![(reference.to_string(), window.candles)],
            Err(_) => Vec::new(),
        }
    };
    let options = async {
        let Some(currency) = ::market_data::deribit_currency_for_symbol(symbol) else { return Vec::new(); };
        match state.windows.options_chains(currency).await {
            Ok(Some(mut chains)) => {
                // The provider identifies the underlying by currency. The mapping above
                // verifies the requested symbol before associating the chains.
                for chain in &mut chains { chain.symbol = symbol.to_string(); }
                chains
            }
            _ => Vec::new(),
        }
    };
    let source = state.bots.history_source();
    let neural_books = if state.bots.feed_history_source().as_ref() == Some(&source) { books.as_slice() } else { &[] };
    let primary_series: Vec<_> = series.iter().filter(|(tf, _)| ladder.contains(tf)).cloned().collect();
    let (cross, options, neural) = tokio::join!(
        tokio::time::timeout(std::time::Duration::from_secs(3), cross),
        tokio::time::timeout(std::time::Duration::from_secs(3), options),
        crate::platform_neural::predict(source.as_str(), symbol, &primary_series, neural_books, as_of_ns)
    );
    platform_algo::runner::ResearchInputs {
        books, cross_market: cross.unwrap_or_default(), options: options.unwrap_or_default(),
        neural: neural.ok().filter(|v| !v.is_null()),
    }
}

/// Run CPU-intensive analysis off the async gateway executor.
#[allow(clippy::too_many_arguments)]
async fn analyze_in_worker(
    config: &PlatformBotConfig, symbol: &str, as_of_ns: i64,
    series: &[(Timeframe, Vec<Candle>)],
    trades: &[(Timeframe, Vec<analytics_core::types::Trade>)],
    events: &[market_data::concepts::ConceptEvent],
    research: Option<&platform_algo::runner::ResearchInputs>,
    extra_slaves: Vec<Box<dyn platform_algo::Slave>>,
    metrics: Option<&Arc<observability::metrics::Registry>>,
) -> platform_algo::MasterDecision {
    let config = config.clone();
    let owned_symbol = symbol.to_string();
    let series = series.to_vec();
    let trades = trades.to_vec();
    let events = events.to_vec();
    let research = research.cloned();
    let metrics = metrics.cloned();
    match tokio::task::spawn_blocking(move || analyze_symbol_with_research_and_slaves(
        &config, &owned_symbol, as_of_ns, &series, &trades, &events,
        research.as_ref(), extra_slaves, metrics.as_deref(),
    )).await {
        Ok(decision) => decision,
        Err(error) => {
            tracing::error!(%error, %symbol, "platform analysis worker failed");
            platform_algo::MasterDecision::no_trade(symbol, as_of_ns, "analysis worker failed")
        }
    }
}
