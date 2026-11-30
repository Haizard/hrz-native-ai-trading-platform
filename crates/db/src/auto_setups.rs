//! User-scoped deterministic setups with an explicit expiry.

use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::error::DbError;
use crate::repositories::{dt_to_ns, ns_to_dt};

/// A setup to store.
#[derive(Debug, Clone, PartialEq)]
pub struct NewAutoSetup {
    /// Instrument.
    pub symbol: String,
    /// Decision timeframe.
    pub timeframe: String,
    /// Direction.
    pub direction: String,
    /// Entry zone lower edge.
    pub entry_low: f64,
    /// Entry zone upper edge.
    pub entry_high: f64,
    /// Stop zone lower edge.
    pub stop_low: f64,
    /// Stop zone upper edge.
    pub stop_high: f64,
    /// Target zone lower edge.
    pub target_low: f64,
    /// Target zone upper edge.
    pub target_high: f64,
    /// Ranking score, not a probability.
    pub confidence: f64,
    /// Stage reasons from the deterministic scanner.
    pub evidence: serde_json::Value,
    /// Generation instant, unix nanoseconds.
    pub generated_at: i64,
    /// Pending-window end, unix nanoseconds.
    pub expires_at: i64,
}

/// A stored setup.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AutoSetupRow {
    /// Row id.
    pub id: Uuid,
    /// Owning user.
    pub user_id: Uuid,
    /// Symbol.
    pub symbol: String,
    /// Timeframe.
    pub timeframe: String,
    /// Direction.
    pub direction: String,
    /// Entry zone lower edge.
    pub entry_low: f64,
    /// Entry zone upper edge.
    pub entry_high: f64,
    /// Stop zone lower edge.
    pub stop_low: f64,
    /// Stop zone upper edge.
    pub stop_high: f64,
    /// Target zone lower edge.
    pub target_low: f64,
    /// Target zone upper edge.
    pub target_high: f64,
    /// Ranking score.
    pub confidence: f64,
    /// Stage reasons.
    pub evidence: serde_json::Value,
    /// Generation instant, unix nanoseconds.
    pub generated_at: i64,
    /// Pending-window end, unix nanoseconds.
    pub expires_at: i64,
    /// Current status.
    pub status: String,
    /// Settlement instant, unix nanoseconds.
    pub settled_at: Option<i64>,
    /// Realized return at settlement.
    pub realized_return: Option<f64>,
}

const SELECT: &str = "SELECT id, user_id, symbol, timeframe, direction, entry_low, entry_high, \
                      stop_low, stop_high, target_low, target_high, confidence, evidence, \
                      generated_at, expires_at, status, settled_at, realized_return \
                      FROM auto_setups";

fn from_row(row: &sqlx::postgres::PgRow) -> Result<AutoSetupRow, DbError> {
    Ok(AutoSetupRow {
        id: row.try_get("id")?,
        user_id: row.try_get("user_id")?,
        symbol: row.try_get("symbol")?,
        timeframe: row.try_get("timeframe")?,
        direction: row.try_get("direction")?,
        entry_low: row.try_get("entry_low")?,
        entry_high: row.try_get("entry_high")?,
        stop_low: row.try_get("stop_low")?,
        stop_high: row.try_get("stop_high")?,
        target_low: row.try_get("target_low")?,
        target_high: row.try_get("target_high")?,
        confidence: row.try_get("confidence")?,
        evidence: row.try_get("evidence")?,
        generated_at: dt_to_ns(row.try_get("generated_at")?),
        expires_at: dt_to_ns(row.try_get("expires_at")?),
        status: row.try_get("status")?,
        settled_at: row
            .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("settled_at")?
            .map(dt_to_ns),
        realized_return: row.try_get("realized_return")?,
    })
}

/// Store one setup.
pub async fn insert_setup(
    pool: &PgPool,
    user_id: Uuid,
    new: &NewAutoSetup,
) -> Result<AutoSetupRow, DbError> {
    let row = sqlx::query(
        "INSERT INTO auto_setups \
         (user_id, symbol, timeframe, direction, entry_low, entry_high, stop_low, stop_high, \
          target_low, target_high, confidence, evidence, generated_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14) RETURNING \
         id, user_id, symbol, timeframe, direction, entry_low, entry_high, stop_low, stop_high, \
         target_low, target_high, confidence, evidence, generated_at, expires_at, status, \
         settled_at, realized_return",
    )
    .bind(user_id)
    .bind(new.symbol.to_uppercase())
    .bind(&new.timeframe)
    .bind(&new.direction)
    .bind(new.entry_low)
    .bind(new.entry_high)
    .bind(new.stop_low)
    .bind(new.stop_high)
    .bind(new.target_low)
    .bind(new.target_high)
    .bind(new.confidence)
    .bind(&new.evidence)
    .bind(ns_to_dt(new.generated_at))
    .bind(ns_to_dt(new.expires_at))
    .fetch_one(pool)
    .await?;
    from_row(&row)
}

/// List a user's setups, newest first.
pub async fn list_setups(
    pool: &PgPool,
    user_id: Uuid,
    symbol: Option<&str>,
    active_only: bool,
    limit: i64,
) -> Result<Vec<AutoSetupRow>, DbError> {
    let mut sql = format!("{SELECT} WHERE user_id = $1");
    if symbol.is_some() {
        sql.push_str(" AND symbol = $2");
    }
    if active_only {
        sql.push_str(" AND status IN ('Pending', 'Triggered')");
    }
    sql.push_str(" ORDER BY generated_at DESC LIMIT $3");
    let query = sqlx::query(&sql).bind(user_id);
    let rows = if let Some(symbol) = symbol {
        query.bind(symbol.to_uppercase()).bind(limit).fetch_all(pool).await?
    } else {
        // Postgres cannot infer the type of an unused $2, so use a shorter
        // statement when no symbol filter is supplied.
        let mut fallback = format!("{SELECT} WHERE user_id = $1");
        if active_only {
            fallback.push_str(" AND status IN ('Pending', 'Triggered')");
        }
        fallback.push_str(" ORDER BY generated_at DESC LIMIT $2");
        sqlx::query(&fallback)
            .bind(user_id)
            .bind(limit)
            .fetch_all(pool)
            .await?
    };
    rows.iter().map(from_row).collect()
}

/// List all active setups across users for the background task.
pub async fn list_active_setups(pool: &PgPool) -> Result<Vec<AutoSetupRow>, DbError> {
    let rows = sqlx::query(&format!(
        "{SELECT} WHERE status IN ('Pending', 'Triggered') ORDER BY generated_at"
    ))
    .fetch_all(pool)
    .await?;
    rows.iter().map(from_row).collect()
}

/// Settle a setup once.
pub async fn settle_setup(
    pool: &PgPool,
    user_id: Uuid,
    id: Uuid,
    status: &str,
    realized_return: f64,
    settled_at: i64,
) -> Result<Option<AutoSetupRow>, DbError> {
    let row = sqlx::query(
        "UPDATE auto_setups SET status = $3, realized_return = $4, settled_at = $5 \
         WHERE id = $1 AND user_id = $2 AND settled_at IS NULL RETURNING \
         id, user_id, symbol, timeframe, direction, entry_low, entry_high, stop_low, stop_high, \
         target_low, target_high, confidence, evidence, generated_at, expires_at, status, \
         settled_at, realized_return",
    )
    .bind(id)
    .bind(user_id)
    .bind(status)
    .bind(realized_return)
    .bind(ns_to_dt(settled_at))
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(from_row).transpose()
}

/// Remove a superseded setup and its chart zones by row id.
pub async fn delete_setup(pool: &PgPool, user_id: Uuid, id: Uuid) -> Result<bool, DbError> {
    let result = sqlx::query("DELETE FROM auto_setups WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}
