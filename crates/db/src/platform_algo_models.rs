//! Persistence for platform-owned trained model artifacts.
use sqlx::PgPool;

/// Save the most recent model for a symbol and timeframe.
pub async fn save(
    pool: &PgPool,
    symbol: &str,
    timeframe: &str,
    trained_at_ns: i64,
    artifact: &serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO platform_algo_models (symbol, timeframe, trained_at_ns, artifact) VALUES ($1, $2, $3, $4) ON CONFLICT (symbol, timeframe) DO UPDATE SET trained_at_ns = EXCLUDED.trained_at_ns, artifact = EXCLUDED.artifact WHERE platform_algo_models.trained_at_ns <= EXCLUDED.trained_at_ns")
        .bind(symbol).bind(timeframe).bind(trained_at_ns).bind(artifact).execute(pool).await?;
    Ok(())
}

/// Load persisted model artifacts for startup recovery.
pub async fn list(pool: &PgPool) -> Result<Vec<serde_json::Value>, sqlx::Error> {
    let rows: Vec<(serde_json::Value,)> =
        sqlx::query_as("SELECT artifact FROM platform_algo_models ORDER BY trained_at_ns")
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}
