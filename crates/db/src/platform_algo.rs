//! Storage for the platform-owned algo bot (master + slave reports).

use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::error::DbError;
use crate::repositories::{dt_to_ns, ns_to_dt};

/// Stored platform bot config row.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlatformAlgoBotRow {
    /// Bot id.
    pub id: Uuid,
    /// Name.
    pub name: String,
    /// Mode: paper/live.
    pub mode: String,
    /// Venue.
    pub venue: String,
    /// Status: active/paused/killed.
    pub status: String,
    /// Symbol universe JSON.
    pub symbol_universe: serde_json::Value,
    /// Ladder JSON.
    pub ladder: serde_json::Value,
    /// Cadence seconds.
    pub cadence_sec: i32,
    /// Capital.
    pub capital: f64,
    /// Max daily loss percent.
    pub max_daily_loss_pct: f64,
    /// Max position percent.
    pub max_position_pct: f64,
    /// Max open positions.
    pub max_open_positions: i32,
    /// Symbol cooldown seconds.
    pub symbol_cooldown_sec: i32,
    /// Kill switch.
    pub kill_switch: bool,
    /// Broker account ref.
    pub broker_account_ref: Option<String>,
    /// Selected Deriv options account id for platform automation.
    pub deriv_account_id: Option<String>,
    /// Selected Deriv environment: demo | real.
    pub deriv_environment: Option<String>,
    /// Slave config JSON.
    pub slaves: serde_json::Value,
    /// Created at ns.
    pub created_at: i64,
    /// Updated at ns.
    pub updated_at: i64,
}

/// New platform bot config.
#[derive(Debug, Clone, PartialEq)]
pub struct NewPlatformAlgoBot {
    /// Name.
    pub name: String,
    /// Mode.
    pub mode: String,
    /// Venue.
    pub venue: String,
    /// Status.
    pub status: String,
    /// Symbol universe JSON.
    pub symbol_universe: serde_json::Value,
    /// Ladder JSON.
    pub ladder: serde_json::Value,
    /// Cadence seconds.
    pub cadence_sec: i32,
    /// Capital.
    pub capital: f64,
    /// Max daily loss percent.
    pub max_daily_loss_pct: f64,
    /// Max position percent.
    pub max_position_pct: f64,
    /// Max open positions.
    pub max_open_positions: i32,
    /// Symbol cooldown seconds.
    pub symbol_cooldown_sec: i32,
    /// Kill switch.
    pub kill_switch: bool,
    /// Broker account ref.
    pub broker_account_ref: Option<String>,
    /// Selected Deriv options account id for platform automation.
    pub deriv_account_id: Option<String>,
    /// Selected Deriv environment: demo | real.
    pub deriv_environment: Option<String>,
    /// Slave config JSON.
    pub slaves: serde_json::Value,
}

fn bot_from_row(row: &sqlx::postgres::PgRow) -> Result<PlatformAlgoBotRow, DbError> {
    Ok(PlatformAlgoBotRow {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        mode: row.try_get("mode")?,
        venue: row.try_get("venue")?,
        status: row.try_get("status")?,
        symbol_universe: row.try_get("symbol_universe")?,
        ladder: row.try_get("ladder")?,
        cadence_sec: row.try_get("cadence_sec")?,
        capital: row.try_get("capital")?,
        max_daily_loss_pct: row.try_get("max_daily_loss_pct")?,
        max_position_pct: row.try_get("max_position_pct")?,
        max_open_positions: row.try_get("max_open_positions")?,
        symbol_cooldown_sec: row.try_get("symbol_cooldown_sec")?,
        kill_switch: row.try_get("kill_switch")?,
        broker_account_ref: row.try_get("broker_account_ref")?,
        deriv_account_id: row.try_get("deriv_account_id")?,
        deriv_environment: row.try_get("deriv_environment")?,
        slaves: row.try_get("slaves")?,
        created_at: dt_to_ns(row.try_get("created_at")?),
        updated_at: dt_to_ns(row.try_get("updated_at")?),
    })
}

/// Create a platform algo bot config.
pub async fn create_bot(pool: &PgPool, new: &NewPlatformAlgoBot) -> Result<PlatformAlgoBotRow, DbError> {
    let row = sqlx::query(
        "INSERT INTO platform_algo_bots \
         (name, mode, venue, status, symbol_universe, ladder, cadence_sec, capital, \
          max_daily_loss_pct, max_position_pct, max_open_positions, symbol_cooldown_sec, \
          kill_switch, broker_account_ref, deriv_account_id, deriv_environment, slaves) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17) \
         RETURNING id,name,mode,venue,status,symbol_universe,ladder,cadence_sec,capital,\
                   max_daily_loss_pct,max_position_pct,max_open_positions,symbol_cooldown_sec,\
                   kill_switch,broker_account_ref,deriv_account_id,deriv_environment,slaves,created_at,updated_at",
    )
    .bind(&new.name)
    .bind(&new.mode)
    .bind(&new.venue)
    .bind(&new.status)
    .bind(&new.symbol_universe)
    .bind(&new.ladder)
    .bind(new.cadence_sec)
    .bind(new.capital)
    .bind(new.max_daily_loss_pct)
    .bind(new.max_position_pct)
    .bind(new.max_open_positions)
    .bind(new.symbol_cooldown_sec)
    .bind(new.kill_switch)
    .bind(&new.broker_account_ref)
    .bind(&new.deriv_account_id)
    .bind(&new.deriv_environment)
    .bind(&new.slaves)
    .fetch_one(pool)
    .await?;
    bot_from_row(&row)
}

/// Get a platform algo bot by id.
pub async fn get_bot(pool: &PgPool, id: Uuid) -> Result<Option<PlatformAlgoBotRow>, DbError> {
    let row = sqlx::query(
        "SELECT id,name,mode,venue,status,symbol_universe,ladder,cadence_sec,capital,\
                max_daily_loss_pct,max_position_pct,max_open_positions,symbol_cooldown_sec,\
                kill_switch,broker_account_ref,deriv_account_id,deriv_environment,slaves,created_at,updated_at \
         FROM platform_algo_bots WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(bot_from_row).transpose()
}

/// List platform algo bots.
pub async fn list_bots(pool: &PgPool, limit: i64) -> Result<Vec<PlatformAlgoBotRow>, DbError> {
    let rows = sqlx::query(
        "SELECT id,name,mode,venue,status,symbol_universe,ladder,cadence_sec,capital,\
                max_daily_loss_pct,max_position_pct,max_open_positions,symbol_cooldown_sec,\
                kill_switch,broker_account_ref,deriv_account_id,deriv_environment,slaves,created_at,updated_at \
         FROM platform_algo_bots ORDER BY created_at DESC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    rows.iter().map(bot_from_row).collect()
}

/// Read the selected watch/auto-trade platform bot id, if any.
pub async fn active_bot_id(pool: &PgPool) -> Result<Option<Uuid>, DbError> {
    let id: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT active_bot_id FROM platform_algo_state WHERE id = 1")
            .fetch_optional(pool)
            .await?;
    Ok(id.flatten())
}

/// Persist the selected watch/auto-trade platform bot id.
pub async fn set_active_bot(pool: &PgPool, bot_id: Option<Uuid>) -> Result<Option<Uuid>, DbError> {
    let saved: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO platform_algo_state (id, active_bot_id, updated_at) \
         VALUES (1, $1, now()) \
         ON CONFLICT (id) DO UPDATE SET active_bot_id = EXCLUDED.active_bot_id, updated_at = now() \
         RETURNING active_bot_id",
    )
    .bind(bot_id)
    .fetch_one(pool)
    .await?;
    Ok(saved)
}

/// Stored run row.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlatformAlgoRunRow {
    /// Run id.
    pub id: Uuid,
    /// Bot id.
    pub bot_id: Uuid,
    /// Started at ns.
    pub started_at: i64,
    /// Finished at ns.
    pub finished_at: Option<i64>,
    /// Status.
    pub status: String,
    /// Symbols scanned.
    pub symbols_scanned: i32,
    /// Decisions count.
    pub decisions_count: i32,
    /// Error.
    pub error: Option<String>,
}

fn run_from_row(row: &sqlx::postgres::PgRow) -> Result<PlatformAlgoRunRow, DbError> {
    Ok(PlatformAlgoRunRow {
        id: row.try_get("id")?,
        bot_id: row.try_get("bot_id")?,
        started_at: dt_to_ns(row.try_get("started_at")?),
        finished_at: row
            .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("finished_at")?
            .map(dt_to_ns),
        status: row.try_get("status")?,
        symbols_scanned: row.try_get("symbols_scanned")?,
        decisions_count: row.try_get("decisions_count")?,
        error: row.try_get("error")?,
    })
}

/// Create a run row.
pub async fn create_run(pool: &PgPool, bot_id: Uuid, started_at_ns: i64) -> Result<PlatformAlgoRunRow, DbError> {
    let row = sqlx::query(
        "INSERT INTO platform_algo_runs (bot_id, started_at, status) VALUES ($1,$2,'running') \
         RETURNING id,bot_id,started_at,finished_at,status,symbols_scanned,decisions_count,error",
    )
    .bind(bot_id)
    .bind(ns_to_dt(started_at_ns))
    .fetch_one(pool)
    .await?;
    run_from_row(&row)
}

/// Finish a run row.
pub async fn finish_run(
    pool: &PgPool,
    run_id: Uuid,
    finished_at_ns: i64,
    status: &str,
    symbols_scanned: i32,
    decisions_count: i32,
    error: Option<&str>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE platform_algo_runs SET finished_at=$2,status=$3,symbols_scanned=$4,decisions_count=$5,error=$6 WHERE id=$1",
    )
    .bind(run_id)
    .bind(ns_to_dt(finished_at_ns))
    .bind(status)
    .bind(symbols_scanned)
    .bind(decisions_count)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(())
}

/// New slave report row.
#[derive(Debug, Clone, PartialEq)]
pub struct NewPlatformSlaveReport {
    /// Run id.
    pub run_id: Uuid,
    /// Bot id.
    pub bot_id: Uuid,
    /// Symbol.
    pub symbol: String,
    /// Slave id.
    pub slave_id: String,
    /// Observation timestamp ns.
    pub as_of_ns: i64,
    /// Ladder JSON.
    pub ladder: serde_json::Value,
    /// Direction.
    pub direction: String,
    /// Strength.
    pub strength: f64,
    /// Confidence.
    pub confidence: f64,
    /// Vote eligible.
    pub vote_eligible: bool,
    /// Veto.
    pub veto: bool,
    /// Data quality JSON.
    pub data_quality: serde_json::Value,
    /// Full report JSON.
    pub report: serde_json::Value,
}

/// Insert a slave report.
pub async fn insert_slave_report(pool: &PgPool, new: &NewPlatformSlaveReport) -> Result<Uuid, DbError> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO platform_slave_reports \
         (run_id,bot_id,symbol,slave_id,as_of_ns,ladder,direction,strength,confidence,vote_eligible,veto,data_quality,report) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) RETURNING id",
    )
    .bind(new.run_id)
    .bind(new.bot_id)
    .bind(&new.symbol)
    .bind(&new.slave_id)
    .bind(new.as_of_ns)
    .bind(&new.ladder)
    .bind(&new.direction)
    .bind(new.strength)
    .bind(new.confidence)
    .bind(new.vote_eligible)
    .bind(new.veto)
    .bind(&new.data_quality)
    .bind(&new.report)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

/// New master decision row.
#[derive(Debug, Clone, PartialEq)]
pub struct NewPlatformDecision {
    /// Run id.
    pub run_id: Uuid,
    /// Bot id.
    pub bot_id: Uuid,
    /// Symbol.
    pub symbol: String,
    /// As-of ns.
    pub as_of_ns: i64,
    /// Decision.
    pub decision: String,
    /// Score.
    pub score: f64,
    /// Confidence.
    pub confidence: f64,
    /// Used sources JSON.
    pub used_sources: serde_json::Value,
    /// Ignored sources JSON.
    pub ignored_sources: serde_json::Value,
    /// Disagreements JSON.
    pub disagreements: serde_json::Value,
    /// Explanation JSON.
    pub explanation: serde_json::Value,
}

/// Insert a master decision.
pub async fn insert_decision(pool: &PgPool, new: &NewPlatformDecision) -> Result<Uuid, DbError> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO platform_algo_decisions \
         (run_id,bot_id,symbol,as_of_ns,decision,score,confidence,used_sources,ignored_sources,disagreements,explanation) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING id",
    )
    .bind(new.run_id)
    .bind(new.bot_id)
    .bind(&new.symbol)
    .bind(new.as_of_ns)
    .bind(&new.decision)
    .bind(new.score)
    .bind(new.confidence)
    .bind(&new.used_sources)
    .bind(&new.ignored_sources)
    .bind(&new.disagreements)
    .bind(&new.explanation)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

/// List recent runs for a bot.
pub async fn list_runs(pool: &PgPool, bot_id: Uuid, limit: i64) -> Result<Vec<PlatformAlgoRunRow>, DbError> {
    let rows = sqlx::query(
        "SELECT id,bot_id,started_at,finished_at,status,symbols_scanned,decisions_count,error \
         FROM platform_algo_runs WHERE bot_id=$1 ORDER BY started_at DESC LIMIT $2",
    )
    .bind(bot_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    rows.iter().map(run_from_row).collect()
}

/// Stored master decision row.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlatformDecisionRow {
    /// Decision id.
    pub id: Uuid,
    /// Run id.
    pub run_id: Uuid,
    /// Bot id.
    pub bot_id: Uuid,
    /// Symbol.
    pub symbol: String,
    /// As-of ns.
    pub as_of_ns: i64,
    /// BUY | SELL | WAIT | NO_TRADE.
    pub decision: String,
    /// Score.
    pub score: f64,
    /// Confidence.
    pub confidence: f64,
    /// Used sources JSON.
    pub used_sources: serde_json::Value,
    /// Ignored sources JSON.
    pub ignored_sources: serde_json::Value,
    /// Disagreements JSON.
    pub disagreements: serde_json::Value,
    /// Explanation JSON.
    pub explanation: serde_json::Value,
    /// Created at ns.
    pub created_at: i64,
}

fn decision_from_row(row: &sqlx::postgres::PgRow) -> Result<PlatformDecisionRow, DbError> {
    Ok(PlatformDecisionRow {
        id: row.try_get("id")?,
        run_id: row.try_get("run_id")?,
        bot_id: row.try_get("bot_id")?,
        symbol: row.try_get("symbol")?,
        as_of_ns: row.try_get("as_of_ns")?,
        decision: row.try_get("decision")?,
        score: row.try_get("score")?,
        confidence: row.try_get("confidence")?,
        used_sources: row.try_get("used_sources")?,
        ignored_sources: row.try_get("ignored_sources")?,
        disagreements: row.try_get("disagreements")?,
        explanation: row.try_get("explanation")?,
        created_at: dt_to_ns(row.try_get("created_at")?),
    })
}

/// List recent master decisions for a bot, optionally filtered by symbol.
pub async fn list_decisions(
    pool: &PgPool,
    bot_id: Uuid,
    symbol: Option<&str>,
    limit: i64,
) -> Result<Vec<PlatformDecisionRow>, DbError> {
    let rows = sqlx::query(
        "SELECT id,run_id,bot_id,symbol,as_of_ns,decision,score,confidence,used_sources,\
                ignored_sources,disagreements,explanation,created_at \
         FROM platform_algo_decisions \
         WHERE bot_id=$1 AND ($2::text IS NULL OR symbol=$2) \
         ORDER BY created_at DESC LIMIT $3",
    )
    .bind(bot_id)
    .bind(symbol)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    rows.iter().map(decision_from_row).collect()
}

/// Aggregated per-slave health for a bot (from persisted slave reports).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlatformSlaveHealthRow {
    /// Slave id.
    pub slave_id: String,
    /// Total persisted reports.
    pub reports: i64,
    /// Reports where the slave was vote-eligible.
    pub vote_eligible_reports: i64,
    /// Reports that carried a hard veto.
    pub vetoes: i64,
    /// Reports whose direction was `unknown` (unavailable).
    pub unavailable_reports: i64,
    /// Mean confidence across reports.
    pub avg_confidence: f64,
    /// Most recent `as_of_ns`.
    pub last_as_of_ns: Option<i64>,
    /// Most recent report insert time (ns).
    pub last_seen_ns: Option<i64>,
}

/// Per-slave health summary for a platform bot.
pub async fn slave_health(
    pool: &PgPool,
    bot_id: Uuid,
) -> Result<Vec<PlatformSlaveHealthRow>, DbError> {
    let rows = sqlx::query(
        "SELECT slave_id, \
                COUNT(*)::bigint AS reports, \
                COUNT(*) FILTER (WHERE vote_eligible)::bigint AS vote_eligible_reports, \
                COUNT(*) FILTER (WHERE veto)::bigint AS vetoes, \
                COUNT(*) FILTER (WHERE direction = 'unknown')::bigint AS unavailable_reports, \
                COALESCE(AVG(confidence), 0.0)::double precision AS avg_confidence, \
                MAX(as_of_ns) AS last_as_of_ns, \
                MAX(created_at) AS last_seen_at \
         FROM platform_slave_reports WHERE bot_id=$1 \
         GROUP BY slave_id ORDER BY slave_id",
    )
    .bind(bot_id)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(PlatformSlaveHealthRow {
                slave_id: row.try_get("slave_id")?,
                reports: row.try_get("reports")?,
                vote_eligible_reports: row.try_get("vote_eligible_reports")?,
                vetoes: row.try_get("vetoes")?,
                unavailable_reports: row.try_get("unavailable_reports")?,
                avg_confidence: row.try_get("avg_confidence")?,
                last_as_of_ns: row.try_get("last_as_of_ns")?,
                last_seen_ns: row
                    .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("last_seen_at")?
                    .map(dt_to_ns),
            })
        })
        .collect()
}

/// Stored slave report row (payload for replay/audit).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlatformSlaveReportRow {
    /// Report id.
    pub id: Uuid,
    /// Run id.
    pub run_id: Uuid,
    /// Bot id.
    pub bot_id: Uuid,
    /// Symbol.
    pub symbol: String,
    /// Slave id.
    pub slave_id: String,
    /// Observation timestamp ns.
    pub as_of_ns: i64,
    /// Direction.
    pub direction: String,
    /// Vote eligible.
    pub vote_eligible: bool,
    /// Veto.
    pub veto: bool,
    /// Full report JSON as persisted.
    pub report: serde_json::Value,
    /// Created at ns.
    pub created_at: i64,
}

fn slave_report_row(row: &sqlx::postgres::PgRow) -> Result<PlatformSlaveReportRow, DbError> {
    Ok(PlatformSlaveReportRow {
        id: row.try_get("id")?,
        run_id: row.try_get("run_id")?,
        bot_id: row.try_get("bot_id")?,
        symbol: row.try_get("symbol")?,
        slave_id: row.try_get("slave_id")?,
        as_of_ns: row.try_get("as_of_ns")?,
        direction: row.try_get("direction")?,
        vote_eligible: row.try_get("vote_eligible")?,
        veto: row.try_get("veto")?,
        report: row.try_get("report")?,
        created_at: dt_to_ns(row.try_get("created_at")?),
    })
}

/// List persisted slave report payloads for one run + symbol (for replay/audit).
pub async fn list_slave_reports_for_run(
    pool: &PgPool,
    run_id: Uuid,
    symbol: &str,
) -> Result<Vec<PlatformSlaveReportRow>, DbError> {
    let rows = sqlx::query(
        "SELECT id,run_id,bot_id,symbol,slave_id,as_of_ns,direction,vote_eligible,veto,report,created_at \
         FROM platform_slave_reports WHERE run_id=$1 AND symbol=$2 ORDER BY created_at ASC, slave_id ASC",
    )
    .bind(run_id)
    .bind(symbol)
    .fetch_all(pool)
    .await?;
    rows.iter().map(slave_report_row).collect()
}

/// List master decisions for one run + symbol.
pub async fn list_decisions_for_run(
    pool: &PgPool,
    run_id: Uuid,
    symbol: &str,
) -> Result<Vec<PlatformDecisionRow>, DbError> {
    let rows = sqlx::query(
        "SELECT id,run_id,bot_id,symbol,as_of_ns,decision,score,confidence,used_sources,\
                ignored_sources,disagreements,explanation,created_at \
         FROM platform_algo_decisions WHERE run_id=$1 AND symbol=$2 ORDER BY created_at DESC",
    )
    .bind(run_id)
    .bind(symbol)
    .fetch_all(pool)
    .await?;
    rows.iter().map(decision_from_row).collect()
}

/// Get a run by id.
pub async fn get_run(pool: &PgPool, run_id: Uuid) -> Result<Option<PlatformAlgoRunRow>, DbError> {
    let row = sqlx::query(
        "SELECT id,bot_id,started_at,finished_at,status,symbols_scanned,decisions_count,error \
         FROM platform_algo_runs WHERE id=$1",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(run_from_row).transpose()
}

/// List master decisions for one run (all symbols).
pub async fn list_decisions_for_run_all(
    pool: &PgPool,
    run_id: Uuid,
    limit: i64,
) -> Result<Vec<PlatformDecisionRow>, DbError> {
    let rows = sqlx::query(
        "SELECT id,run_id,bot_id,symbol,as_of_ns,decision,score,confidence,used_sources,\
                ignored_sources,disagreements,explanation,created_at \
         FROM platform_algo_decisions WHERE run_id=$1 ORDER BY created_at DESC LIMIT $2",
    )
    .bind(run_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    rows.iter().map(decision_from_row).collect()
}

// ---------------------------------------------------------------------------
// Phase 4: platform-owned paper execution ledger (orders, positions, PnL).
// ---------------------------------------------------------------------------

/// Find a platform bot by name + venue (most recent first).
pub async fn find_bot_by_name(
    pool: &PgPool,
    name: &str,
    venue: &str,
) -> Result<Option<PlatformAlgoBotRow>, DbError> {
    let row = sqlx::query(
        "SELECT id,name,mode,venue,status,symbol_universe,ladder,cadence_sec,capital,\
                max_daily_loss_pct,max_position_pct,max_open_positions,symbol_cooldown_sec,\
                kill_switch,broker_account_ref,deriv_account_id,deriv_environment,slaves,created_at,updated_at \
         FROM platform_algo_bots WHERE name = $1 AND venue = $2 \
         ORDER BY created_at ASC LIMIT 1",
    )
    .bind(name)
    .bind(venue)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(bot_from_row).transpose()
}

/// Update a platform bot's configured capital.
pub async fn set_bot_capital(pool: &PgPool, id: Uuid, capital: f64) -> Result<(), DbError> {
    sqlx::query("UPDATE platform_algo_bots SET capital = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(capital)
        .execute(pool)
        .await?;
    Ok(())
}

/// Update a platform bot's lifecycle status (`active` | `paused` | `killed`).
pub async fn set_bot_status(pool: &PgPool, id: Uuid, status: &str) -> Result<bool, DbError> {
    let result =
        sqlx::query("UPDATE platform_algo_bots SET status = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(status)
            .execute(pool)
            .await?;
    Ok(result.rows_affected() > 0)
}

/// Set a platform bot's kill switch flag.
pub async fn set_bot_kill_switch(
    pool: &PgPool,
    id: Uuid,
    kill_switch: bool,
) -> Result<bool, DbError> {
    let result = sqlx::query(
        "UPDATE platform_algo_bots SET kill_switch = $2, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(kill_switch)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Partial config update for a platform bot. `None` fields stay unchanged.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlatformBotConfigUpdate {
    /// Optional replacement slave configuration.
    pub slaves: Option<serde_json::Value>,
    /// Symbol universe JSON (array of strings).
    pub symbol_universe: Option<serde_json::Value>,
    /// Ladder JSON (array of timeframe strings).
    pub ladder: Option<serde_json::Value>,
    /// Cadence seconds.
    pub cadence_sec: Option<i32>,
    /// Capital.
    pub capital: Option<f64>,
    /// Max daily loss percent.
    pub max_daily_loss_pct: Option<f64>,
    /// Max position percent.
    pub max_position_pct: Option<f64>,
    /// Max open positions.
    pub max_open_positions: Option<i32>,
    /// Symbol cooldown seconds.
    pub symbol_cooldown_sec: Option<i32>,
    /// Connected broker account reference (UUID string) for venue execution.
    pub broker_account_ref: Option<Option<String>>,
    /// Selected Deriv options account id (outer None = unchanged, inner None = clear).
    pub deriv_account_id: Option<Option<String>>,
    /// Selected Deriv environment: demo | real (outer None = unchanged).
    pub deriv_environment: Option<Option<String>>,
}

/// Apply a partial config update to a platform bot. Returns the updated row, or
/// `None` when the bot does not exist.
pub async fn update_bot_config(
    pool: &PgPool,
    id: Uuid,
    update: &PlatformBotConfigUpdate,
) -> Result<Option<PlatformAlgoBotRow>, DbError> {
    let broker_account_ref = update.broker_account_ref.clone().unwrap_or(None);
    let set_broker_account_ref = update.broker_account_ref.is_some();
    let deriv_account_id = update.deriv_account_id.clone().unwrap_or(None);
    let set_deriv_account_id = update.deriv_account_id.is_some();
    let deriv_environment = update.deriv_environment.clone().unwrap_or(None);
    let set_deriv_environment = update.deriv_environment.is_some();
    let row = sqlx::query(
        "UPDATE platform_algo_bots SET \
             symbol_universe = COALESCE($2, symbol_universe), \
             ladder = COALESCE($3, ladder), \
             cadence_sec = COALESCE($4, cadence_sec), \
             capital = COALESCE($5, capital), \
             max_daily_loss_pct = COALESCE($6, max_daily_loss_pct), \
             max_position_pct = COALESCE($7, max_position_pct), \
             max_open_positions = COALESCE($8, max_open_positions), \
             symbol_cooldown_sec = COALESCE($9, symbol_cooldown_sec), \
             slaves = COALESCE($10, slaves), \
             broker_account_ref = CASE WHEN $11 THEN $12 ELSE broker_account_ref END, \
             deriv_account_id = CASE WHEN $13 THEN $14 ELSE deriv_account_id END, \
             deriv_environment = CASE WHEN $15 THEN $16 ELSE deriv_environment END, \
             updated_at = now() \
         WHERE id = $1 \
         RETURNING id,name,mode,venue,status,symbol_universe,ladder,cadence_sec,capital,\
                   max_daily_loss_pct,max_position_pct,max_open_positions,symbol_cooldown_sec,\
                   kill_switch,broker_account_ref,deriv_account_id,deriv_environment,slaves,created_at,updated_at",
    )
    .bind(id)
    .bind(&update.symbol_universe)
    .bind(&update.ladder)
    .bind(update.cadence_sec)
    .bind(update.capital)
    .bind(update.max_daily_loss_pct)
    .bind(update.max_position_pct)
    .bind(update.max_open_positions)
    .bind(update.symbol_cooldown_sec)
    .bind(&update.slaves)
    .bind(set_broker_account_ref)
    .bind(&broker_account_ref)
    .bind(set_deriv_account_id)
    .bind(&deriv_account_id)
    .bind(set_deriv_environment)
    .bind(&deriv_environment)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(bot_from_row).transpose()
}

/// Apply a searched/backtested strategy candidate to a bot (slaves/fusion/execution/risk).
/// This updates platform-owned bot config only; it never touches live orders.
pub async fn apply_strategy_candidate(
    pool: &PgPool,
    id: Uuid,
    slaves: Option<serde_json::Value>,
    fusion: Option<serde_json::Value>,
    execution: Option<serde_json::Value>,
    max_daily_loss_pct: Option<f64>,
    max_position_pct: Option<f64>,
    max_open_positions: Option<i32>,
    symbol_cooldown_sec: Option<i32>,
    capital: Option<f64>,
) -> Result<bool, DbError> {
    let result = sqlx::query(
        "UPDATE platform_algo_bots SET \
             slaves = COALESCE($2, slaves), \
             fusion = COALESCE($3, fusion), \
             execution = COALESCE($4, execution), \
             max_daily_loss_pct = COALESCE($5, max_daily_loss_pct), \
             max_position_pct = COALESCE($6, max_position_pct), \
             max_open_positions = COALESCE($7, max_open_positions), \
             symbol_cooldown_sec = COALESCE($8, symbol_cooldown_sec), \
             capital = COALESCE($9, capital), \
             updated_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .bind(slaves)
    .bind(fusion)
    .bind(execution)
    .bind(max_daily_loss_pct)
    .bind(max_position_pct)
    .bind(max_open_positions)
    .bind(symbol_cooldown_sec)
    .bind(capital)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Delete a platform bot (cascades runs/reports/decisions/orders/positions).
pub async fn delete_bot(pool: &PgPool, id: Uuid) -> Result<bool, DbError> {
    let result = sqlx::query("DELETE FROM platform_algo_bots WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// New platform paper order record.
#[derive(Debug, Clone, PartialEq)]
/// New platform order record.
pub struct NewPlatformOrder {
    /// Bot id.
    pub bot_id: Uuid,
    /// Run id.
    pub run_id: Option<Uuid>,
    /// Decision id.
    pub decision_id: Option<Uuid>,
    /// Idempotency key (unique per bot).
    pub client_order_id: String,
    /// Symbol.
    pub symbol: String,
    /// entry | exit.
    pub action: String,
    /// buy | sell.
    pub side: String,
    /// Base quantity.
    pub quantity: f64,
    /// Fill price.
    pub price: f64,
    /// Filled notional.
    pub notional: f64,
    /// Fee paid.
    pub fee: f64,
    /// filled | rejected | ...
    pub status: String,
    /// Reason / trigger.
    pub reason: Option<String>,
    /// Extra structured metadata.
    pub metadata: serde_json::Value,
    /// Fill timestamp ns (None for non-filled intents).
    pub filled_at_ns: Option<i64>,
    /// Execution mode: `paper` | `live_shadow` | `live`.
    pub execution_mode: String,
    /// Venue order id (live only).
    pub venue_order_id: Option<String>,
    /// Whether this live-mode record was a dry-run/shadow (no venue order sent).
    pub live_dry_run: bool,
    /// Raw venue response / reconciliation payload.
    pub venue_response: serde_json::Value,
}

impl NewPlatformOrder {
    /// Paper order constructor defaults (backward-compatible).
    #[must_use]
    pub fn paper(
        bot_id: Uuid,
        run_id: Option<Uuid>,
        decision_id: Option<Uuid>,
        client_order_id: String,
        symbol: String,
        action: String,
        side: String,
        quantity: f64,
        price: f64,
        notional: f64,
        fee: f64,
        status: String,
        reason: Option<String>,
        metadata: serde_json::Value,
        filled_at_ns: Option<i64>,
    ) -> Self {
        Self {
            bot_id,
            run_id,
            decision_id,
            client_order_id,
            symbol,
            action,
            side,
            quantity,
            price,
            notional,
            fee,
            status,
            reason,
            metadata,
            filled_at_ns,
            execution_mode: "paper".to_string(),
            venue_order_id: None,
            live_dry_run: false,
            venue_response: serde_json::json!({}),
        }
    }
}

/// Insert an order idempotently. Returns `None` when the client order id
/// already exists for this bot.
pub async fn insert_order(
    pool: &PgPool,
    new: &NewPlatformOrder,
) -> Result<Option<Uuid>, DbError> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO platform_algo_orders \
         (bot_id,run_id,decision_id,client_order_id,symbol,action,side,quantity,price,notional,fee,status,reason,metadata,filled_at,execution_mode,venue_order_id,live_dry_run,venue_response) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19) \
         ON CONFLICT (bot_id, client_order_id) DO NOTHING \
         RETURNING id",
    )
    .bind(new.bot_id)
    .bind(new.run_id)
    .bind(new.decision_id)
    .bind(&new.client_order_id)
    .bind(&new.symbol)
    .bind(&new.action)
    .bind(&new.side)
    .bind(new.quantity)
    .bind(new.price)
    .bind(new.notional)
    .bind(new.fee)
    .bind(&new.status)
    .bind(&new.reason)
    .bind(&new.metadata)
    .bind(new.filled_at_ns.map(ns_to_dt))
    .bind(&new.execution_mode)
    .bind(&new.venue_order_id)
    .bind(new.live_dry_run)
    .bind(&new.venue_response)
    .fetch_optional(pool)
    .await?;
    Ok(id)
}

/// The stored per-bot execution config (`{}` when never set).
///
/// Written by the strategy lab when it deploys a candidate, read by the run
/// loop so a promoted hedge rule actually applies to the paper bot.
pub async fn bot_execution(pool: &PgPool, id: Uuid) -> Result<serde_json::Value, DbError> {
    let value: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT execution FROM platform_algo_bots WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    Ok(value.unwrap_or_else(|| serde_json::json!({})))
}

/// New platform position record.
#[derive(Debug, Clone, PartialEq)]
pub struct NewPlatformPosition {
    /// Bot id.
    pub bot_id: Uuid,
    /// Symbol.
    pub symbol: String,
    /// long | short.
    pub side: String,
    /// primary | hedge.
    pub leg: String,
    /// Base quantity.
    pub quantity: f64,
    /// Entry fill price.
    pub entry_price: f64,
    /// Stop loss.
    pub stop_loss: Option<f64>,
    /// Take profit.
    pub take_profit: Option<f64>,
    /// Entry fee.
    pub entry_fee: f64,
    /// Opening decision id.
    pub opened_decision_id: Option<Uuid>,
    /// Opening order id.
    pub open_order_id: Option<Uuid>,
    /// Open timestamp ns.
    pub opened_at_ns: i64,
    /// Extra metadata.
    pub metadata: serde_json::Value,
}

/// Insert an open position. Returns `None` if an open position already exists
/// for this bot/symbol (unique partial index).
pub async fn insert_position(
    pool: &PgPool,
    new: &NewPlatformPosition,
) -> Result<Option<Uuid>, DbError> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO platform_algo_positions \
         (bot_id,symbol,side,leg,status,quantity,entry_price,stop_loss,take_profit,entry_fee,\
          opened_decision_id,open_order_id,opened_at,metadata) \
         VALUES ($1,$2,$3,$4,'open',$5,$6,$7,$8,$9,$10,$11,$12,$13) \
         ON CONFLICT DO NOTHING \
         RETURNING id",
    )
    .bind(new.bot_id)
    .bind(&new.symbol)
    .bind(&new.side)
    .bind(&new.leg)
    .bind(new.quantity)
    .bind(new.entry_price)
    .bind(new.stop_loss)
    .bind(new.take_profit)
    .bind(new.entry_fee)
    .bind(new.opened_decision_id)
    .bind(new.open_order_id)
    .bind(ns_to_dt(new.opened_at_ns))
    .bind(&new.metadata)
    .fetch_optional(pool)
    .await?;
    Ok(id)
}

/// Stored platform position row.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlatformPositionRow {
    /// Position id.
    pub id: Uuid,
    /// Bot id.
    pub bot_id: Uuid,
    /// Symbol.
    pub symbol: String,
    /// long | short.
    pub side: String,
    /// primary | hedge.
    pub leg: String,
    /// open | closed.
    pub status: String,
    /// Quantity.
    pub quantity: f64,
    /// Entry price.
    pub entry_price: f64,
    /// Stop loss.
    pub stop_loss: Option<f64>,
    /// Take profit.
    pub take_profit: Option<f64>,
    /// Entry fee.
    pub entry_fee: f64,
    /// Exit price.
    pub exit_price: Option<f64>,
    /// Exit fee.
    pub exit_fee: f64,
    /// Realized PnL.
    pub realized_pnl: Option<f64>,
    /// Exit reason.
    pub exit_reason: Option<String>,
    /// Opening decision id.
    pub opened_decision_id: Option<Uuid>,
    /// Opening order id.
    pub open_order_id: Option<Uuid>,
    /// Closing order id.
    pub close_order_id: Option<Uuid>,
    /// Opened at ns.
    pub opened_at: i64,
    /// Closed at ns.
    pub closed_at: Option<i64>,
    /// Metadata.
    pub metadata: serde_json::Value,
}

fn position_from_row(row: &sqlx::postgres::PgRow) -> Result<PlatformPositionRow, DbError> {
    Ok(PlatformPositionRow {
        id: row.try_get("id")?,
        bot_id: row.try_get("bot_id")?,
        symbol: row.try_get("symbol")?,
        side: row.try_get("side")?,
        leg: row.try_get("leg")?,
        status: row.try_get("status")?,
        quantity: row.try_get("quantity")?,
        entry_price: row.try_get("entry_price")?,
        stop_loss: row.try_get("stop_loss")?,
        take_profit: row.try_get("take_profit")?,
        entry_fee: row.try_get("entry_fee")?,
        exit_price: row.try_get("exit_price")?,
        exit_fee: row.try_get("exit_fee")?,
        realized_pnl: row.try_get("realized_pnl")?,
        exit_reason: row.try_get("exit_reason")?,
        opened_decision_id: row.try_get("opened_decision_id")?,
        open_order_id: row.try_get("open_order_id")?,
        close_order_id: row.try_get("close_order_id")?,
        opened_at: dt_to_ns(row.try_get("opened_at")?),
        closed_at: row
            .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("closed_at")?
            .map(dt_to_ns),
        metadata: row.try_get("metadata")?,
    })
}

const POSITION_COLUMNS: &str = "id,bot_id,symbol,side,leg,status,quantity,entry_price,stop_loss,\
    take_profit,entry_fee,exit_price,exit_fee,realized_pnl,exit_reason,opened_decision_id,\
    open_order_id,close_order_id,opened_at,closed_at,metadata";

/// List open positions for a bot.
pub async fn list_open_positions(
    pool: &PgPool,
    bot_id: Uuid,
) -> Result<Vec<PlatformPositionRow>, DbError> {
    let sql = format!(
        "SELECT {POSITION_COLUMNS} FROM platform_algo_positions \
         WHERE bot_id = $1 AND status = 'open' ORDER BY opened_at ASC"
    );
    let rows = sqlx::query(&sql).bind(bot_id).fetch_all(pool).await?;
    rows.iter().map(position_from_row).collect()
}

/// Get the open primary position for one symbol, if any.
pub async fn get_open_position(
    pool: &PgPool,
    bot_id: Uuid,
    symbol: &str,
) -> Result<Option<PlatformPositionRow>, DbError> {
    get_open_position_leg(pool, bot_id, symbol, "primary").await
}

/// Get the open position for one symbol and leg (`primary` or `hedge`).
pub async fn get_open_position_leg(
    pool: &PgPool,
    bot_id: Uuid,
    symbol: &str,
    leg: &str,
) -> Result<Option<PlatformPositionRow>, DbError> {
    let sql = format!(
        "SELECT {POSITION_COLUMNS} FROM platform_algo_positions \
         WHERE bot_id = $1 AND symbol = $2 AND leg = $3 AND status = 'open' LIMIT 1"
    );
    let row = sqlx::query(&sql)
        .bind(bot_id)
        .bind(symbol)
        .bind(leg)
        .fetch_optional(pool)
        .await?;
    row.as_ref().map(position_from_row).transpose()
}

/// List positions for a bot (most recent first).
pub async fn list_positions(
    pool: &PgPool,
    bot_id: Uuid,
    limit: i64,
) -> Result<Vec<PlatformPositionRow>, DbError> {
    let sql = format!(
        "SELECT {POSITION_COLUMNS} FROM platform_algo_positions \
         WHERE bot_id = $1 ORDER BY opened_at DESC LIMIT $2"
    );
    let rows = sqlx::query(&sql)
        .bind(bot_id)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    rows.iter().map(position_from_row).collect()
}

/// Closed positions for a bot in chronological close order, newest `limit`
/// included. Used for performance/equity-curve aggregation.
pub async fn list_closed_positions(
    pool: &PgPool,
    bot_id: Uuid,
    limit: i64,
) -> Result<Vec<PlatformPositionRow>, DbError> {
    let sql = format!(
        "SELECT {POSITION_COLUMNS} FROM ( \
             SELECT {POSITION_COLUMNS} FROM platform_algo_positions \
             WHERE bot_id = $1 AND status = 'closed' \
             ORDER BY closed_at DESC LIMIT $2 \
         ) recent ORDER BY closed_at ASC"
    );
    let rows = sqlx::query(&sql)
        .bind(bot_id)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    rows.iter().map(position_from_row).collect()
}

/// Close an open position with exit details. Returns false if no open row.
#[allow(clippy::too_many_arguments)]
pub async fn close_position(
    pool: &PgPool,
    position_id: Uuid,
    exit_price: f64,
    exit_fee: f64,
    realized_pnl: f64,
    exit_reason: &str,
    close_order_id: Option<Uuid>,
    closed_at_ns: i64,
) -> Result<bool, DbError> {
    let result = sqlx::query(
        "UPDATE platform_algo_positions \
         SET status='closed', exit_price=$2, exit_fee=$3, realized_pnl=$4, exit_reason=$5, \
             close_order_id=$6, closed_at=$7, updated_at=now() \
         WHERE id=$1 AND status='open'",
    )
    .bind(position_id)
    .bind(exit_price)
    .bind(exit_fee)
    .bind(realized_pnl)
    .bind(exit_reason)
    .bind(close_order_id)
    .bind(ns_to_dt(closed_at_ns))
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Total realized PnL across closed positions.
pub async fn realized_pnl_total(pool: &PgPool, bot_id: Uuid) -> Result<f64, DbError> {
    let value: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(realized_pnl), 0.0)::double precision \
         FROM platform_algo_positions WHERE bot_id=$1 AND status='closed'",
    )
    .bind(bot_id)
    .fetch_one(pool)
    .await?;
    Ok(value)
}

/// Realized PnL on closed positions closed at/after `since_ns`.
pub async fn realized_pnl_since(
    pool: &PgPool,
    bot_id: Uuid,
    since_ns: i64,
) -> Result<f64, DbError> {
    let value: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(realized_pnl), 0.0)::double precision \
         FROM platform_algo_positions WHERE bot_id=$1 AND status='closed' AND closed_at >= $2",
    )
    .bind(bot_id)
    .bind(ns_to_dt(since_ns))
    .fetch_one(pool)
    .await?;
    Ok(value)
}

/// Latest filled order timestamp for a symbol (cooldown accounting).
pub async fn last_filled_order_ns(
    pool: &PgPool,
    bot_id: Uuid,
    symbol: &str,
) -> Result<Option<i64>, DbError> {
    let ts: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT MAX(COALESCE(filled_at, created_at)) FROM platform_algo_orders \
         WHERE bot_id=$1 AND symbol=$2 AND status='filled'",
    )
    .bind(bot_id)
    .bind(symbol)
    .fetch_one(pool)
    .await?;
    Ok(ts.map(dt_to_ns))
}

/// Recent idempotency keys for a bot (replay protection).
pub async fn recent_order_client_ids(
    pool: &PgPool,
    bot_id: Uuid,
    limit: i64,
) -> Result<Vec<String>, DbError> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT client_order_id FROM platform_algo_orders \
         WHERE bot_id=$1 ORDER BY created_at DESC LIMIT $2",
    )
    .bind(bot_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Stored platform order row.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlatformOrderRow {
    /// Order id.
    pub id: Uuid,
    /// Bot id.
    pub bot_id: Uuid,
    /// Run id.
    pub run_id: Option<Uuid>,
    /// Decision id.
    pub decision_id: Option<Uuid>,
    /// Idempotency key.
    pub client_order_id: String,
    /// Symbol.
    pub symbol: String,
    /// entry | exit.
    pub action: String,
    /// buy | sell.
    pub side: String,
    /// Quantity.
    pub quantity: f64,
    /// Price.
    pub price: f64,
    /// Notional.
    pub notional: f64,
    /// Fee.
    pub fee: f64,
    /// Status.
    pub status: String,
    /// Reason.
    pub reason: Option<String>,
    /// Metadata.
    pub metadata: serde_json::Value,
    /// Created at ns.
    pub created_at: i64,
    /// Filled at ns.
    pub filled_at: Option<i64>,
    /// Execution mode (`paper` | `live_shadow` | `live`).
    pub execution_mode: String,
    /// Venue order id (live only).
    pub venue_order_id: Option<String>,
    /// Whether this was a live dry-run/shadow record.
    pub live_dry_run: bool,
    /// Venue response/reconciliation payload.
    pub venue_response: serde_json::Value,
}

fn order_from_row(row: &sqlx::postgres::PgRow) -> Result<PlatformOrderRow, DbError> {
    Ok(PlatformOrderRow {
        id: row.try_get("id")?,
        bot_id: row.try_get("bot_id")?,
        run_id: row.try_get("run_id")?,
        decision_id: row.try_get("decision_id")?,
        client_order_id: row.try_get("client_order_id")?,
        symbol: row.try_get("symbol")?,
        action: row.try_get("action")?,
        side: row.try_get("side")?,
        quantity: row.try_get("quantity")?,
        price: row.try_get("price")?,
        notional: row.try_get("notional")?,
        fee: row.try_get("fee")?,
        status: row.try_get("status")?,
        reason: row.try_get("reason")?,
        metadata: row.try_get("metadata")?,
        created_at: dt_to_ns(row.try_get("created_at")?),
        filled_at: row
            .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("filled_at")?
            .map(dt_to_ns),
        execution_mode: row
            .try_get::<Option<String>, _>("execution_mode")?
            .unwrap_or_else(|| "paper".to_string()),
        venue_order_id: row.try_get("venue_order_id")?,
        live_dry_run: row.try_get::<Option<bool>, _>("live_dry_run")?.unwrap_or(false),
        venue_response: row
            .try_get::<Option<serde_json::Value>, _>("venue_response")?
            .unwrap_or_else(|| serde_json::json!({})),
    })
}

/// List recent orders for a bot (newest first).
pub async fn list_orders(
    pool: &PgPool,
    bot_id: Uuid,
    limit: i64,
) -> Result<Vec<PlatformOrderRow>, DbError> {
    let rows = sqlx::query(
        "SELECT id,bot_id,run_id,decision_id,client_order_id,symbol,action,side,quantity,price,\
                notional,fee,status,reason,metadata,created_at,filled_at,\
                execution_mode,venue_order_id,live_dry_run,venue_response \
         FROM platform_algo_orders WHERE bot_id=$1 ORDER BY created_at DESC LIMIT $2",
    )
    .bind(bot_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    rows.iter().map(order_from_row).collect()
}

// ---------------------------------------------------------------------------
// Phase 6: live-mode arm/gate persistence.
// ---------------------------------------------------------------------------

/// Persisted live arm row.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlatformLiveArmRow {
    /// Bot id.
    pub bot_id: Uuid,
    /// Armed flag.
    pub armed: bool,
    /// Dry-run/shadow only.
    pub dry_run: bool,
    /// Confirmation hash (opaque).
    pub confirmation_hash: Option<String>,
    /// Operator identity.
    pub armed_by: Option<String>,
    /// Reason.
    pub reason: Option<String>,
    /// Max notional cap in quote currency.
    pub max_notional_usd: f64,
    /// Max orders per run.
    pub max_orders_per_run: i32,
    /// Armed at ns.
    pub armed_at: Option<i64>,
    /// Expires at ns.
    pub expires_at: Option<i64>,
    /// Updated at ns.
    pub updated_at: i64,
}

fn live_arm_from_row(row: &sqlx::postgres::PgRow) -> Result<PlatformLiveArmRow, DbError> {
    Ok(PlatformLiveArmRow {
        bot_id: row.try_get("bot_id")?,
        armed: row.try_get("armed")?,
        dry_run: row.try_get("dry_run")?,
        confirmation_hash: row.try_get("confirmation_hash")?,
        armed_by: row.try_get("armed_by")?,
        reason: row.try_get("reason")?,
        max_notional_usd: row.try_get("max_notional_usd")?,
        max_orders_per_run: row.try_get("max_orders_per_run")?,
        armed_at: row
            .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("armed_at")?
            .map(dt_to_ns),
        expires_at: row
            .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("expires_at")?
            .map(dt_to_ns),
        updated_at: dt_to_ns(row.try_get("updated_at")?),
    })
}

/// Get live arm state for a bot.
pub async fn get_live_arm(pool: &PgPool, bot_id: Uuid) -> Result<Option<PlatformLiveArmRow>, DbError> {
    let row = sqlx::query(
        "SELECT bot_id,armed,dry_run,confirmation_hash,armed_by,reason,max_notional_usd,max_orders_per_run,armed_at,expires_at,updated_at \
         FROM platform_algo_live_arms WHERE bot_id=$1",
    )
    .bind(bot_id)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(live_arm_from_row).transpose()
}

/// Upsert (arm) live state for a bot.
pub async fn upsert_live_arm(
    pool: &PgPool,
    bot_id: Uuid,
    armed: bool,
    dry_run: bool,
    confirmation_hash: Option<&str>,
    armed_by: Option<&str>,
    reason: Option<&str>,
    max_notional_usd: f64,
    max_orders_per_run: i32,
    armed_at_ns: Option<i64>,
    expires_at_ns: Option<i64>,
) -> Result<PlatformLiveArmRow, DbError> {
    let row = sqlx::query(
        "INSERT INTO platform_algo_live_arms \
         (bot_id,armed,dry_run,confirmation_hash,armed_by,reason,max_notional_usd,max_orders_per_run,armed_at,expires_at,updated_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,now()) \
         ON CONFLICT (bot_id) DO UPDATE SET \
           armed=EXCLUDED.armed,dry_run=EXCLUDED.dry_run,confirmation_hash=EXCLUDED.confirmation_hash,\
           armed_by=EXCLUDED.armed_by,reason=EXCLUDED.reason,max_notional_usd=EXCLUDED.max_notional_usd,\
           max_orders_per_run=EXCLUDED.max_orders_per_run,armed_at=EXCLUDED.armed_at,expires_at=EXCLUDED.expires_at,updated_at=now() \
         RETURNING bot_id,armed,dry_run,confirmation_hash,armed_by,reason,max_notional_usd,max_orders_per_run,armed_at,expires_at,updated_at",
    )
    .bind(bot_id)
    .bind(armed)
    .bind(dry_run)
    .bind(confirmation_hash)
    .bind(armed_by)
    .bind(reason)
    .bind(max_notional_usd)
    .bind(max_orders_per_run)
    .bind(armed_at_ns.map(ns_to_dt))
    .bind(expires_at_ns.map(ns_to_dt))
    .fetch_one(pool)
    .await?;
    live_arm_from_row(&row)
}

/// Update a platform order with venue response/status (reconciliation/live send).
pub async fn update_order_venue_result(
    pool: &PgPool,
    order_id: Uuid,
    status: &str,
    venue_order_id: Option<&str>,
    venue_response: serde_json::Value,
    filled_at_ns: Option<i64>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE platform_algo_orders SET status=$2, venue_order_id=COALESCE($3, venue_order_id), venue_response=$4, filled_at=COALESCE($5, filled_at), updated_at=now() WHERE id=$1",
    )
    .bind(order_id)
    .bind(status)
    .bind(venue_order_id)
    .bind(venue_response)
    .bind(filled_at_ns.map(ns_to_dt))
    .execute(pool)
    .await?;
    Ok(())
}

/// List recent live (non-paper) orders for reconciliation.
pub async fn list_live_orders(
    pool: &PgPool,
    bot_id: Uuid,
    limit: i64,
) -> Result<Vec<PlatformOrderRow>, DbError> {
    let rows = sqlx::query(
        "SELECT id,bot_id,run_id,decision_id,client_order_id,symbol,action,side,quantity,price,\
                notional,fee,status,reason,metadata,created_at,filled_at,\
                execution_mode,venue_order_id,live_dry_run,venue_response \
         FROM platform_algo_orders WHERE bot_id=$1 AND execution_mode IN ('live','live_shadow') ORDER BY created_at DESC LIMIT $2",
    )
    .bind(bot_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    rows.iter().map(order_from_row).collect()
}

/// Update bot mode/status/kill_switch operational fields.
pub async fn update_bot_operational(
    pool: &PgPool,
    id: Uuid,
    mode: Option<&str>,
    status: Option<&str>,
    kill_switch: Option<bool>,
) -> Result<Option<PlatformAlgoBotRow>, DbError> {
    let row = sqlx::query(
        "UPDATE platform_algo_bots SET \
             mode = COALESCE($2, mode), \
             status = COALESCE($3, status), \
             kill_switch = COALESCE($4, kill_switch), \
             updated_at = now() \
         WHERE id = $1 \
         RETURNING id,name,mode,venue,status,symbol_universe,ladder,cadence_sec,capital,\
                   max_daily_loss_pct,max_position_pct,max_open_positions,symbol_cooldown_sec,\
                   kill_switch,broker_account_ref,deriv_account_id,deriv_environment,slaves,created_at,updated_at",
    )
    .bind(id)
    .bind(mode)
    .bind(status)
    .bind(kill_switch)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(bot_from_row).transpose()
}
use chrono::{DateTime, Utc};

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
/// New fill/trade row for a live order.
pub struct NewPlatformFill {
    /// Bot id.
    pub bot_id: Uuid,
    /// Order id.
    pub order_id: Option<Uuid>,
    /// Venue.
    pub venue: String,
    /// Symbol.
    pub symbol: String,
    /// Venue trade id.
    pub trade_id: String,
    /// Client order id.
    pub client_order_id: String,
    /// Venue order id.
    pub venue_order_id: String,
    /// buy/sell.
    pub side: String,
    /// Filled qty.
    pub qty: f64,
    /// Fill price.
    pub price: f64,
    /// Quote qty.
    pub quote_qty: f64,
    /// Fee amount.
    pub fee: f64,
    /// Fee asset.
    pub fee_asset: String,
    /// Maker flag.
    pub is_maker: bool,
    /// Trade time.
    pub traded_at: Option<DateTime<Utc>>,
    /// Raw metadata.
    pub metadata: serde_json::Value,
}

/// Insert a fill row (idempotent by venue/symbol/trade_id).
pub async fn insert_fill(pool: &PgPool, f: &NewPlatformFill) -> Result<bool, DbError> {
    let res = sqlx::query(
        "INSERT INTO platform_algo_fills (bot_id,order_id,venue,symbol,trade_id,client_order_id,venue_order_id,side,qty,price,quote_qty,fee,fee_asset,is_maker,traded_at,metadata) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16) ON CONFLICT (venue,symbol,trade_id) DO NOTHING"
    )
    .bind(f.bot_id).bind(f.order_id).bind(&f.venue).bind(&f.symbol).bind(&f.trade_id)
    .bind(&f.client_order_id).bind(&f.venue_order_id).bind(&f.side).bind(f.qty).bind(f.price)
    .bind(f.quote_qty).bind(f.fee).bind(&f.fee_asset).bind(f.is_maker).bind(f.traded_at).bind(&f.metadata)
    .execute(pool).await?;
    Ok(res.rows_affected() > 0)
}

/// List fills for an order.
pub async fn list_fills_for_order(pool: &PgPool, order_id: Uuid) -> Result<Vec<serde_json::Value>, DbError> {
    let rows = sqlx::query("SELECT trade_id,qty,price,quote_qty,fee,fee_asset,is_maker,traded_at,metadata FROM platform_algo_fills WHERE order_id=$1 ORDER BY traded_at ASC NULLS LAST, created_at ASC")
        .bind(order_id).fetch_all(pool).await?;
    Ok(rows.iter().map(|r| serde_json::json!({
        "trade_id": r.try_get::<String,_>("trade_id").unwrap_or_default(),
        "qty": r.try_get::<f64,_>("qty").unwrap_or(0.0),
        "price": r.try_get::<f64,_>("price").unwrap_or(0.0),
        "quote_qty": r.try_get::<f64,_>("quote_qty").unwrap_or(0.0),
        "fee": r.try_get::<f64,_>("fee").unwrap_or(0.0),
        "fee_asset": r.try_get::<String,_>("fee_asset").unwrap_or_default(),
        "is_maker": r.try_get::<bool,_>("is_maker").unwrap_or(false),
        "traded_at": r.try_get::<Option<DateTime<Utc>>,_>("traded_at").ok().flatten().map(|dt| dt.timestamp_millis()),
        "metadata": r.try_get::<serde_json::Value,_>("metadata").unwrap_or(serde_json::json!({})),
    })).collect())
}

/// Record an operator action audit row.
pub async fn record_operator_action(pool: &PgPool, bot_id: Option<Uuid>, actor: &str, action: &str, details: serde_json::Value) -> Result<Uuid, DbError> {
    let id: Uuid = sqlx::query_scalar("INSERT INTO platform_algo_operator_actions (bot_id,actor,action,details) VALUES ($1,$2,$3,$4) RETURNING id")
        .bind(bot_id).bind(actor).bind(action).bind(details).fetch_one(pool).await?;
    Ok(id)
}

/// Insert an account snapshot/drift record.
pub async fn insert_account_snapshot(pool: &PgPool, bot_id: Uuid, venue: &str, balances: serde_json::Value, positions: serde_json::Value, drift: serde_json::Value, has_drift: bool) -> Result<Uuid, DbError> {
    let id: Uuid = sqlx::query_scalar("INSERT INTO platform_algo_account_snapshots (bot_id,venue,balances,positions,drift,has_drift) VALUES ($1,$2,$3,$4,$5,$6) RETURNING id")
        .bind(bot_id).bind(venue).bind(balances).bind(positions).bind(drift).bind(has_drift).fetch_one(pool).await?;
    Ok(id)
}

/// Load the newest exchange account snapshot for Telegram/status summaries.
pub async fn latest_account_snapshot(pool: &PgPool, bot_id: Uuid) -> Result<Option<serde_json::Value>, DbError> {
    let row = sqlx::query("SELECT venue,balances,positions,drift,has_drift,created_at FROM platform_algo_account_snapshots WHERE bot_id=$1 ORDER BY created_at DESC LIMIT 1")
        .bind(bot_id).fetch_optional(pool).await?;
    Ok(row.map(|r| serde_json::json!({
        "venue": r.try_get::<String,_>("venue").unwrap_or_default(),
        "balances": r.try_get::<serde_json::Value,_>("balances").unwrap_or(serde_json::json!({})),
        "positions": r.try_get::<serde_json::Value,_>("positions").unwrap_or(serde_json::json!([])),
        "drift": r.try_get::<serde_json::Value,_>("drift").unwrap_or(serde_json::json!([])),
        "has_drift": r.try_get::<bool,_>("has_drift").unwrap_or(false),
        "created_at": r.try_get::<DateTime<Utc>,_>("created_at").ok().map(|dt| dt.timestamp()),
    })))
}

/// List recent operator actions for a bot.
pub async fn list_operator_actions(pool: &PgPool, bot_id: Uuid, limit: i64) -> Result<Vec<serde_json::Value>, DbError> {
    let rows = sqlx::query("SELECT id,actor,action,details,created_at FROM platform_algo_operator_actions WHERE bot_id=$1 ORDER BY created_at DESC LIMIT $2")
        .bind(bot_id).bind(limit).fetch_all(pool).await?;
    Ok(rows.iter().map(|r| serde_json::json!({
        "id": r.try_get::<Uuid,_>("id").ok(),
        "actor": r.try_get::<String,_>("actor").unwrap_or_default(),
        "action": r.try_get::<String,_>("action").unwrap_or_default(),
        "details": r.try_get::<serde_json::Value,_>("details").unwrap_or(serde_json::json!({})),
        "created_at": r.try_get::<DateTime<Utc>,_>("created_at").ok().map(|dt| dt.timestamp()),
    })).collect())
}
/// Update order reconciliation state (status/fill/fees).
pub async fn update_order_reconcile_state(
    pool: &PgPool,
    order_id: Uuid,
    status: &str,
    venue_order_id: Option<&str>,
    venue_response: serde_json::Value,
    filled_qty: f64,
    avg_fill_price: Option<f64>,
    fee_asset: Option<&str>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE platform_algo_orders SET status=$2, venue_order_id=COALESCE($3, venue_order_id), venue_response=$4, filled_qty=$5, avg_fill_price=$6, fee_asset=COALESCE($7, fee_asset), last_reconciled_at=now(), updated_at=now(), filled_at=CASE WHEN $2='filled' THEN COALESCE(filled_at, now()) ELSE filled_at END WHERE id=$1",
    )
    .bind(order_id)
    .bind(status)
    .bind(venue_order_id)
    .bind(venue_response)
    .bind(filled_qty)
    .bind(avg_fill_price)
    .bind(fee_asset)
    .execute(pool)
    .await?;
    Ok(())
}
