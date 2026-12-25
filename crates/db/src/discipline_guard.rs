//! Persistence for the paid Discipline Guard add-on.
//!
//! A user opts in and configures daily risk/overtrading limits. Once active the
//! guard is non-negotiable: on a breach it blocks new bots/orders and
//! auto-flattens the user's active bots until the next daily reset.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::error::DbError;

/// A user's Discipline Guard configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardConfig {
    /// Whether the guard is active and enforcing.
    pub enabled: bool,
    /// Maximum realized loss in R per trading day before the guard trips.
    pub daily_max_loss_r: f64,
    /// Maximum number of closed trades per trading day.
    pub max_trades_per_day: i32,
    /// Consecutive losing trades that trip the guard.
    pub max_consecutive_losses: i32,
    /// Rolling window for panic-trade detection, in seconds.
    pub panic_window_sec: i64,
    /// Closed trades inside `panic_window_sec` that count as panic trading.
    pub panic_max_trades: i32,
    /// Cool-down after a panic/consecutive-loss breach, in seconds.
    pub cooldown_sec: i64,
    /// UTC hour at which the trading day resets (0..=23).
    pub daily_reset_utc_hour: i32,
    /// When the row was created.
    pub created_at: DateTime<Utc>,
    /// When the row was last updated.
    pub updated_at: DateTime<Utc>,
}

/// Values a user may set for the guard.
#[derive(Debug, Clone)]
pub struct GuardConfigInput {
    /// Whether the guard is active.
    pub enabled: bool,
    /// Maximum realized loss in R per day.
    pub daily_max_loss_r: f64,
    /// Maximum closed trades per day.
    pub max_trades_per_day: i32,
    /// Consecutive losing trades that trip the guard.
    pub max_consecutive_losses: i32,
    /// Panic detection window in seconds.
    pub panic_window_sec: i64,
    /// Trade count inside the panic window that trips the guard.
    pub panic_max_trades: i32,
    /// Cool-down in seconds.
    pub cooldown_sec: i64,
    /// UTC hour of daily reset.
    pub daily_reset_utc_hour: i32,
}

impl Default for GuardConfigInput {
    fn default() -> Self {
        Self {
            enabled: false,
            daily_max_loss_r: 3.0,
            max_trades_per_day: 8,
            max_consecutive_losses: 3,
            panic_window_sec: 600,
            panic_max_trades: 3,
            cooldown_sec: 900,
            daily_reset_utc_hour: 0,
        }
    }
}

/// The user's state for one trading day.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardDailyState {
    /// Trading-day key (`YYYY-MM-DD`, shifted by the configured UTC reset hour).
    pub day_key: String,
    /// Cumulative realized R for the day.
    pub realized_r: f64,
    /// Closed trades today.
    pub trade_count: i32,
    /// Current consecutive losing trades.
    pub consecutive_losses: i32,
    /// Whether a hard breach has occurred today.
    pub breached: bool,
    /// Machine-readable breach code.
    pub breach_code: Option<String>,
    /// Human-readable breach reason.
    pub breach_reason: Option<String>,
    /// When the breach occurred.
    pub breached_at: Option<DateTime<Utc>>,
    /// Whether the user's active bots were flattened on breach.
    pub flattened: bool,
    /// Optional cool-down expiry.
    pub cooldown_until: Option<DateTime<Utc>>,
    /// Last update time.
    pub updated_at: DateTime<Utc>,
}

/// An audit/event row from the guard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardEvent {
    /// Event id.
    pub id: Uuid,
    /// The user whose bots were affected.
    pub user_id: Uuid,
    /// The bot involved, when known.
    pub bot_id: Option<Uuid>,
    /// Trading-day key.
    pub day_key: String,
    /// Event type (`activated`, `deactivated`, `config_updated`, `breach`, `flatten`, `blocked`).
    pub event_type: String,
    /// Breach code, when applicable.
    pub breach_code: Option<String>,
    /// Human-readable explanation.
    pub reason: String,
    /// Structured context.
    pub details: serde_json::Value,
    /// When the event happened.
    pub created_at: DateTime<Utc>,
}

/// Aggregated closed-trade stats for one user's bots in a time window.
#[derive(Debug, Clone, Default)]
pub struct GuardTradeStats {
    /// Sum of realized `r_multiple`.
    pub realized_r: f64,
    /// Number of closed trades.
    pub trade_count: i32,
    /// Current consecutive losing trades (counted backwards from newest).
    pub consecutive_losses: i32,
    /// Timestamps of closed trades for panic detection.
    pub closed_at: Vec<DateTime<Utc>>,
}

fn row_to_config(row: &sqlx::postgres::PgRow) -> Result<GuardConfig, DbError> {
    Ok(GuardConfig {
        enabled: row.try_get("enabled")?,
        daily_max_loss_r: row.try_get("daily_max_loss_r")?,
        max_trades_per_day: row.try_get("max_trades_per_day")?,
        max_consecutive_losses: row.try_get("max_consecutive_losses")?,
        panic_window_sec: row.try_get("panic_window_sec")?,
        panic_max_trades: row.try_get("panic_max_trades")?,
        cooldown_sec: row.try_get("cooldown_sec")?,
        daily_reset_utc_hour: row.try_get("daily_reset_utc_hour")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn row_to_state(row: &sqlx::postgres::PgRow) -> Result<GuardDailyState, DbError> {
    Ok(GuardDailyState {
        day_key: row.try_get("day_key")?,
        realized_r: row.try_get("realized_r")?,
        trade_count: row.try_get("trade_count")?,
        consecutive_losses: row.try_get("consecutive_losses")?,
        breached: row.try_get("breached")?,
        breach_code: row.try_get("breach_code")?,
        breach_reason: row.try_get("breach_reason")?,
        breached_at: row.try_get("breached_at")?,
        flattened: row.try_get("flattened")?,
        cooldown_until: row.try_get("cooldown_until")?,
        updated_at: row.try_get("updated_at")?,
    })
}

/// Compute the trading-day key for `now` with the user's configured UTC reset hour.
pub fn day_key_for(now: DateTime<Utc>, reset_utc_hour: i32) -> String {
    let shifted = now - chrono::Duration::hours(i64::from(reset_utc_hour));
    shifted.format("%Y-%m-%d").to_string()
}

/// Compute the start and end instants of the trading day containing `now`.
pub fn day_bounds_for(now: DateTime<Utc>, reset_utc_hour: i32) -> (DateTime<Utc>, DateTime<Utc>) {
    let shifted = now - chrono::Duration::hours(i64::from(reset_utc_hour));
    let date: NaiveDate = shifted.date_naive();
    let start = date
        .and_hms_opt(0, 0, 0)
        .expect("valid midnight")
        .and_utc()
        + chrono::Duration::hours(i64::from(reset_utc_hour));
    (start, start + chrono::Duration::hours(24))
}

/// Fetch a user's guard configuration, if configured.
pub async fn get_config(pool: &PgPool, user_id: Uuid) -> Result<Option<GuardConfig>, DbError> {
    let row = sqlx::query(
        "SELECT enabled, daily_max_loss_r, max_trades_per_day, max_consecutive_losses, \
                panic_window_sec, panic_max_trades, cooldown_sec, daily_reset_utc_hour, \
                created_at, updated_at \
         FROM discipline_guard_configs WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(row_to_config).transpose()
}

/// Insert or update a user's guard configuration.
pub async fn upsert_config(
    pool: &PgPool,
    user_id: Uuid,
    input: &GuardConfigInput,
) -> Result<GuardConfig, DbError> {
    let row = sqlx::query(
        "INSERT INTO discipline_guard_configs \
             (user_id, enabled, daily_max_loss_r, max_trades_per_day, max_consecutive_losses, \
              panic_window_sec, panic_max_trades, cooldown_sec, daily_reset_utc_hour) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) \
         ON CONFLICT (user_id) DO UPDATE SET \
             enabled = EXCLUDED.enabled, \
             daily_max_loss_r = EXCLUDED.daily_max_loss_r, \
             max_trades_per_day = EXCLUDED.max_trades_per_day, \
             max_consecutive_losses = EXCLUDED.max_consecutive_losses, \
             panic_window_sec = EXCLUDED.panic_window_sec, \
             panic_max_trades = EXCLUDED.panic_max_trades, \
             cooldown_sec = EXCLUDED.cooldown_sec, \
             daily_reset_utc_hour = EXCLUDED.daily_reset_utc_hour, \
             updated_at = now() \
         RETURNING enabled, daily_max_loss_r, max_trades_per_day, max_consecutive_losses, \
                   panic_window_sec, panic_max_trades, cooldown_sec, daily_reset_utc_hour, \
                   created_at, updated_at",
    )
    .bind(user_id)
    .bind(input.enabled)
    .bind(input.daily_max_loss_r)
    .bind(input.max_trades_per_day)
    .bind(input.max_consecutive_losses)
    .bind(input.panic_window_sec)
    .bind(input.panic_max_trades)
    .bind(input.cooldown_sec)
    .bind(input.daily_reset_utc_hour)
    .fetch_one(pool)
    .await?;
    row_to_config(&row)
}

/// Fetch a user's daily state for `day_key`.
pub async fn get_daily_state(
    pool: &PgPool,
    user_id: Uuid,
    day_key: &str,
) -> Result<Option<GuardDailyState>, DbError> {
    let row = sqlx::query(
        "SELECT day_key, realized_r, trade_count, consecutive_losses, breached, \
                breach_code, breach_reason, breached_at, flattened, cooldown_until, updated_at \
         FROM discipline_guard_daily_state WHERE user_id = $1 AND day_key = $2",
    )
    .bind(user_id)
    .bind(day_key)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(row_to_state).transpose()
}

/// Most recent active cooldown across the user's guard states (if any).
pub async fn latest_cooldown_until(
    pool: &PgPool,
    user_id: Uuid,
) -> Result<Option<chrono::DateTime<Utc>>, DbError> {
    let row = sqlx::query(
        "SELECT cooldown_until FROM discipline_guard_daily_state \
         WHERE user_id = $1 AND cooldown_until IS NOT NULL AND cooldown_until > now() \
         ORDER BY cooldown_until DESC LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|r| r.try_get("cooldown_until").ok()))
}

/// Persist a user's daily state (insert or update).
pub async fn upsert_daily_state(
    pool: &PgPool,
    user_id: Uuid,
    state: &GuardDailyState,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO discipline_guard_daily_state \
             (user_id, day_key, realized_r, trade_count, consecutive_losses, \
              breached, breach_code, breach_reason, breached_at, flattened, cooldown_until) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) \
         ON CONFLICT (user_id, day_key) DO UPDATE SET \
             realized_r = EXCLUDED.realized_r, \
             trade_count = EXCLUDED.trade_count, \
             consecutive_losses = EXCLUDED.consecutive_losses, \
             breached = EXCLUDED.breached, \
             breach_code = COALESCE(EXCLUDED.breach_code, discipline_guard_daily_state.breach_code), \
             breach_reason = COALESCE(EXCLUDED.breach_reason, discipline_guard_daily_state.breach_reason), \
             breached_at = COALESCE(EXCLUDED.breached_at, discipline_guard_daily_state.breached_at), \
             flattened = EXCLUDED.flattened, \
             cooldown_until = EXCLUDED.cooldown_until, \
             updated_at = now()",
    )
    .bind(user_id)
    .bind(&state.day_key)
    .bind(state.realized_r)
    .bind(state.trade_count)
    .bind(state.consecutive_losses)
    .bind(state.breached)
    .bind(&state.breach_code)
    .bind(&state.breach_reason)
    .bind(state.breached_at)
    .bind(state.flattened)
    .bind(state.cooldown_until)
    .execute(pool)
    .await?;
    Ok(())
}

/// Append a guard event to the audit trail.
pub async fn record_event(
    pool: &PgPool,
    user_id: Uuid,
    bot_id: Option<Uuid>,
    day_key: &str,
    event_type: &str,
    breach_code: Option<&str>,
    reason: &str,
    details: serde_json::Value,
) -> Result<Uuid, DbError> {
    let row = sqlx::query(
        "INSERT INTO discipline_guard_events \
             (user_id, bot_id, day_key, event_type, breach_code, reason, details) \
         VALUES ($1,$2,$3,$4,$5,$6,$7) RETURNING id",
    )
    .bind(user_id)
    .bind(bot_id)
    .bind(day_key)
    .bind(event_type)
    .bind(breach_code)
    .bind(reason)
    .bind(details)
    .fetch_one(pool)
    .await?;
    Ok(row.try_get("id")?)
}

/// List a user's recent guard events, newest first.
pub async fn list_events(
    pool: &PgPool,
    user_id: Uuid,
    limit: i64,
) -> Result<Vec<GuardEvent>, DbError> {
    let rows = sqlx::query(
        "SELECT id, user_id, bot_id, day_key, event_type, breach_code, reason, details, created_at \
         FROM discipline_guard_events WHERE user_id = $1 ORDER BY created_at DESC LIMIT $2",
    )
    .bind(user_id)
    .bind(limit.clamp(1, 200))
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(GuardEvent {
                id: row.try_get("id")?,
                user_id: row.try_get("user_id")?,
                bot_id: row.try_get("bot_id")?,
                day_key: row.try_get("day_key")?,
                event_type: row.try_get("event_type")?,
                breach_code: row.try_get("breach_code")?,
                reason: row.try_get("reason")?,
                details: row.try_get("details")?,
                created_at: row.try_get("created_at")?,
            })
        })
        .collect()
}

/// Insert a closed trade for a bot, returning its id.
///
/// Used by imports and by integration tests that seed a bot's realized R.
pub async fn insert_closed_trade(
    pool: &PgPool,
    bot_id: Uuid,
    symbol: &str,
    side: &str,
    entry_price: f64,
    r_multiple: f64,
    at: DateTime<Utc>,
) -> Result<Uuid, DbError> {
    let row = sqlx::query(
        "INSERT INTO trades_executed (bot_id, symbol, side, entry_price, r_multiple, opened_at, closed_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$6) RETURNING id",
    )
    .bind(bot_id)
    .bind(symbol)
    .bind(side)
    .bind(entry_price)
    .bind(r_multiple)
    .bind(at)
    .fetch_one(pool)
    .await?;
    Ok(row.try_get("id")?)
}

/// Aggregate closed-trade results of all of a user's bots inside `[start, end)`.
pub async fn daily_trade_stats(
    pool: &PgPool,
    user_id: Uuid,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<GuardTradeStats, DbError> {
    let rows = sqlx::query(
        "SELECT t.r_multiple, t.closed_at \
         FROM trades_executed t JOIN bots b ON b.id = t.bot_id \
         WHERE b.user_id = $1 AND t.closed_at >= $2 AND t.closed_at < $3 \
           AND t.r_multiple IS NOT NULL \
         ORDER BY t.closed_at DESC",
    )
    .bind(user_id)
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await?;
    let mut stats = GuardTradeStats::default();
    let mut consecutive = true;
    for row in &rows {
        let r: f64 = row.try_get("r_multiple")?;
        let closed_at: DateTime<Utc> = row.try_get("closed_at")?;
        stats.realized_r += r;
        stats.trade_count += 1;
        stats.closed_at.push(closed_at);
        if consecutive && r < 0.0 {
            stats.consecutive_losses += 1;
        } else {
            consecutive = false;
        }
    }
    Ok(stats)
}
