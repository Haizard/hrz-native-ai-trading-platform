//! Persistence for lab-discovered strategies that can be deployed as
//! runtime-registered slaves (platform-algo adapters::dynamic).

use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::repositories::{dt_to_ns, ns_to_dt};

/// One stored lab strategy.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LabSlaveRow {
    /// Row id.
    pub id: Uuid,
    /// Slave id the bot will use; always starts with lab_.
    pub slug: String,
    /// Human label.
    pub name: String,
    /// rules or pine.
    pub kind: String,
    /// Pine source when kind is pine.
    pub source: Option<String>,
    /// Rule set when kind is rules.
    pub params: serde_json::Value,
    /// Timeframes the strategy evaluates.
    pub timeframes: serde_json::Value,
    /// Whether the strategy may vote in fusion.
    pub vote_eligible: bool,
    /// candidate | promoted | retired | rejected.
    pub status: String,
    /// Where the idea came from: prompt, research queries, model label.
    pub origin: serde_json::Value,
    /// The backtest report that justified promotion.
    pub backtest: Option<serde_json::Value>,
    /// Created at ns.
    pub created_at: i64,
    /// Updated at ns.
    pub updated_at: i64,
}

/// A lab strategy to insert or replace.
#[derive(Debug, Clone, PartialEq)]
pub struct NewLabSlave {
    /// Slave id; must start with lab_.
    pub slug: String,
    /// Human label.
    pub name: String,
    /// rules or pine.
    pub kind: String,
    /// Pine source when kind is pine.
    pub source: Option<String>,
    /// Rule set when kind is rules.
    pub params: serde_json::Value,
    /// Timeframes the strategy evaluates.
    pub timeframes: serde_json::Value,
    /// Whether the strategy may vote in fusion.
    pub vote_eligible: bool,
    /// candidate | promoted | retired | rejected.
    pub status: String,
    /// Where the idea came from.
    pub origin: serde_json::Value,
    /// The backtest report that justified promotion.
    pub backtest: Option<serde_json::Value>,
}

const COLUMNS: &str = "id, slug, name, kind, source, params, timeframes, vote_eligible, status, origin, backtest, created_at, updated_at";

fn row_from(row: &sqlx::postgres::PgRow) -> Result<LabSlaveRow, sqlx::Error> {
    Ok(LabSlaveRow {
        id: row.try_get("id")?,
        slug: row.try_get("slug")?,
        name: row.try_get("name")?,
        kind: row.try_get("kind")?,
        source: row.try_get("source")?,
        params: row.try_get("params")?,
        timeframes: row.try_get("timeframes")?,
        vote_eligible: row.try_get("vote_eligible")?,
        status: row.try_get("status")?,
        origin: row.try_get("origin")?,
        backtest: row.try_get("backtest")?,
        created_at: dt_to_ns(row.try_get("created_at")?),
        updated_at: dt_to_ns(row.try_get("updated_at")?),
    })
}

/// Insert a lab strategy, replacing an existing row with the same slug.
pub async fn insert(pool: &PgPool, new: &NewLabSlave) -> Result<LabSlaveRow, sqlx::Error> {
    let sql = format!(
        "INSERT INTO platform_algo_lab_slaves          (slug, name, kind, source, params, timeframes, vote_eligible, status, origin, backtest)          VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)          ON CONFLICT (slug) DO UPDATE SET name = EXCLUDED.name, kind = EXCLUDED.kind,            source = EXCLUDED.source, params = EXCLUDED.params, timeframes = EXCLUDED.timeframes,            vote_eligible = EXCLUDED.vote_eligible, status = EXCLUDED.status,            origin = EXCLUDED.origin, backtest = EXCLUDED.backtest, updated_at = now()          RETURNING {COLUMNS}"
    );
    let row = sqlx::query(&sql)
        .bind(&new.slug)
        .bind(&new.name)
        .bind(&new.kind)
        .bind(&new.source)
        .bind(&new.params)
        .bind(&new.timeframes)
        .bind(new.vote_eligible)
        .bind(&new.status)
        .bind(&new.origin)
        .bind(&new.backtest)
        .fetch_one(pool)
        .await?;
    row_from(&row)
}

/// List lab strategies, newest first, optionally filtered by status.
pub async fn list(pool: &PgPool, status: Option<&str>) -> Result<Vec<LabSlaveRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {COLUMNS} FROM platform_algo_lab_slaves          WHERE ($1::text IS NULL OR status = $1) ORDER BY created_at DESC LIMIT 500"
    );
    let rows = sqlx::query(&sql).bind(status).fetch_all(pool).await?;
    rows.iter().map(row_from).collect()
}

/// Load one lab strategy by id.
pub async fn get(pool: &PgPool, id: Uuid) -> Result<Option<LabSlaveRow>, sqlx::Error> {
    let sql = format!("SELECT {COLUMNS} FROM platform_algo_lab_slaves WHERE id = $1");
    let row = sqlx::query(&sql).bind(id).fetch_optional(pool).await?;
    row.as_ref().map(row_from).transpose()
}

/// Load one lab strategy by slug.
pub async fn get_by_slug(pool: &PgPool, slug: &str) -> Result<Option<LabSlaveRow>, sqlx::Error> {
    let sql = format!("SELECT {COLUMNS} FROM platform_algo_lab_slaves WHERE slug = $1");
    let row = sqlx::query(&sql).bind(slug).fetch_optional(pool).await?;
    row.as_ref().map(row_from).transpose()
}

/// Move a lab strategy between candidate/promoted/retired/rejected.
pub async fn set_status(pool: &PgPool, id: Uuid, status: &str) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE platform_algo_lab_slaves SET status = $2, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Convert a stored row into the runtime spec the platform algo bot builds a
/// slave from. Returns None when the row can no longer be validated.
#[must_use]
pub fn to_dynamic_spec(row: &LabSlaveRow) -> Option<serde_json::Value> {
    let timeframes = row.timeframes.as_array().map(|values| {
        values
            .iter()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>()
    })?;
    Some(serde_json::json!({
        "id": row.slug,
        "name": row.name,
        "kind": row.kind,
        "source": row.source,
        "params": row.params,
        "timeframes": timeframes,
        "vote_eligible": row.vote_eligible,
    }))
}

/// The stored timestamp as a datetime, for callers that need it back.
#[must_use]
pub fn created_at_dt(row: &LabSlaveRow) -> chrono::DateTime<chrono::Utc> {
    ns_to_dt(row.created_at)
}
