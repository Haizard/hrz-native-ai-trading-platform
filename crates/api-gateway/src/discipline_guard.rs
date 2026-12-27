//! Paid Discipline Guard: user-configured, hard-enforced trading discipline.
//!
//! Not a prop-firm rule set and not advice: once a paid user activates the
//! guard, its limits are **non-negotiable**. Breaching a daily rule locks all
//! of that user's paper and live bots until the next configured daily reset,
//! blocks new bots/resumes, and auto-flattens every active bot. The user can
//! configure the thresholds, but cannot override an active breach.

use axum::extract::{Query, State};
use axum::Json;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::UserContext;
use crate::billing::{enforce_feature, Feature};
use crate::error::ApiError;
use crate::extract::ApiJson;
use crate::AppState;

/// The verdict of one guard check.
#[derive(Debug, Clone)]
pub enum Verdict {
    /// Trading is allowed.
    Allowed,
    /// A rule was breached; the user is locked for the day.
    Blocked {
        /// Machine-readable rule code.
        code: String,
        /// Human-readable explanation.
        reason: String,
        /// Trading day key.
        day_key: String,
    },
}

/// Guard routes fail closed if billing is unavailable. A missing billing
/// service cannot establish that an account has a paid entitlement.
async fn require_paid_guard(state: &AppState, user_id: Uuid) -> Result<(), ApiError> {
    let Some(entitlements) = enforce_feature(state, user_id, Feature::DisciplineGuard).await? else {
        return Err(ApiError::coded(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "BILLING_UNAVAILABLE",
            "Discipline Guard access cannot be verified right now",
        ));
    };
    if entitlements.features.discipline_guard {
        Ok(())
    } else {
        Err(ApiError::coded(
            axum::http::StatusCode::PAYMENT_REQUIRED,
            "PLAN_FEATURE_REQUIRED",
            "Discipline Guard requires an eligible paid plan",
        ))
    }
}

impl Verdict {
    /// Whether trading is allowed.
    #[must_use]
    pub const fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }
}

/// Evaluate the user's current trading day against their guard configuration.
///
/// Updates the persisted daily state from the user's closed bot trades and
/// records a `breach` event the first time a rule trips. The caller is
/// responsible for auto-flattening active bots via [`enforce_breach`].
pub async fn evaluate(
    database: &db::Database,
    user_id: Uuid,
    now: chrono::DateTime<Utc>,
) -> Result<Verdict, db::error::DbError> {
    let pool = database.pool();
    let Some(cfg) = db::discipline_guard::get_config(pool, user_id).await? else {
        return Ok(Verdict::Allowed);
    };
    if !cfg.enabled {
        return Ok(Verdict::Allowed);
    }
    let day_key = db::discipline_guard::day_key_for(now, cfg.daily_reset_utc_hour);
    let (day_start, day_end) = db::discipline_guard::day_bounds_for(now, cfg.daily_reset_utc_hour);
    let stats = db::discipline_guard::daily_trade_stats(pool, user_id, day_start, day_end).await?;
    let mut state = db::discipline_guard::get_daily_state(pool, user_id, &day_key)
        .await?
        .unwrap_or(db::discipline_guard::GuardDailyState {
            day_key: day_key.clone(),
            realized_r: 0.0,
            trade_count: 0,
            consecutive_losses: 0,
            breached: false,
            breach_code: None,
            breach_reason: None,
            breached_at: None,
            flattened: false,
            // Carry forward an active cool-down across the daily reset boundary.
            cooldown_until: db::discipline_guard::latest_cooldown_until(pool, user_id).await?,
            updated_at: now,
        });
    state.realized_r = stats.realized_r;
    state.trade_count = stats.trade_count;
    state.consecutive_losses = stats.consecutive_losses;

    let early_breach = if state.breached {
        Some((
            state.breach_code.clone().unwrap_or_else(|| "BREACH".to_string()),
            state
                .breach_reason
                .clone()
                .unwrap_or_else(|| "discipline guard breach".to_string()),
        ))
    } else if state.cooldown_until.is_some_and(|until| now < until) {
        Some((
            "COOLDOWN_ACTIVE".to_string(),
            format!(
                "Discipline guard cool-down is active until {}. Trading is locked until the cool-down ends.",
                state
                    .cooldown_until
                    .map(|t| t.format("%Y-%m-%d %H:%M:%SZ").to_string())
                    .unwrap_or_else(|| "the configured cool-down".to_string())
            ),
        ))
    } else {
        None
    };

    let breach = early_breach.or_else(|| {
        if state.realized_r <= -cfg.daily_max_loss_r {
            Some((
                "DAILY_LOSS_LIMIT".to_string(),
                format!(
                    "Daily loss limit reached ({:.2}R of {:.2}R allowed). Trading is locked until the next daily reset.",
                    -state.realized_r, cfg.daily_max_loss_r
                ),
            ))
        } else if state.trade_count >= cfg.max_trades_per_day {
            Some((
                "MAX_TRADES_PER_DAY".to_string(),
                format!(
                    "Daily trade limit reached ({} of {} trades). Trading is locked until the next daily reset.",
                    state.trade_count, cfg.max_trades_per_day
                ),
            ))
        } else if state.consecutive_losses >= cfg.max_consecutive_losses {
            Some((
                "CONSECUTIVE_LOSSES".to_string(),
                format!(
                    "{} consecutive losing trades reached the limit of {}. Trading is locked until the next daily reset.",
                    state.consecutive_losses, cfg.max_consecutive_losses
                ),
            ))
        } else {
            let window_start = now - chrono::Duration::seconds(cfg.panic_window_sec);
            let rapid = stats
                .closed_at
                .iter()
                .filter(|ts| **ts >= window_start)
                .count();
            if rapid >= cfg.panic_max_trades as usize {
                Some((
                    "PANIC_TRADING".to_string(),
                    format!(
                        "{} trades closed within {}s (limit {}). Cool-down engaged; trading is locked until the next daily reset.",
                        rapid, cfg.panic_window_sec, cfg.panic_max_trades
                    ),
                ))
            } else {
                None
            }
        }
    });

    if let Some((code, reason)) = breach {
        if !state.breached {
            state.breached = true;
            state.breach_code = Some(code.clone());
            state.breach_reason = Some(reason.clone());
            state.breached_at = Some(now);
            if cfg.cooldown_sec > 0 {
                state.cooldown_until = Some(now + chrono::Duration::seconds(cfg.cooldown_sec));
            }
            db::discipline_guard::record_event(
                pool,
                user_id,
                None,
                &day_key,
                "breach",
                Some(&code),
                &reason,
                serde_json::json!({
                    "realized_r": state.realized_r,
                    "trade_count": state.trade_count,
                    "consecutive_losses": state.consecutive_losses,
                }),
            )
            .await?;
        }
        db::discipline_guard::upsert_daily_state(pool, user_id, &state).await?;
        return Ok(Verdict::Blocked { code, reason, day_key });
    }

    db::discipline_guard::upsert_daily_state(pool, user_id, &state).await?;
    Ok(Verdict::Allowed)
}

/// Auto-flatten all active bots of a user after a breach, once per trading day.
///
/// Kills every running paper and live bot (the live bot's kill switch sends the
/// liquidation order immediately) and marks non-running active bots `killed` in
/// the database so a later `resume` cannot bypass the guard.
pub async fn enforce_breach(
    database: &db::Database,
    supervisor: &crate::bots::BotSupervisor,
    user_id: Uuid,
    day_key: &str,
) -> Result<Vec<Uuid>, db::error::DbError> {
    let pool = database.pool();
    let running = supervisor.kill_user_bots(user_id);
    let bots = db::bots::list_bots(pool, user_id, 200).await?;
    let mut affected = running.clone();
    for bot in &bots {
        if bot.status == "running" || bot.status == "paused" {
            db::bots::set_status(pool, user_id, bot.id, "killed").await?;
            if !affected.contains(&bot.id) {
                affected.push(bot.id);
            }
        }
    }
    if let Some(mut state) = db::discipline_guard::get_daily_state(pool, user_id, day_key).await? {
        if !state.flattened {
            state.flattened = true;
            db::discipline_guard::upsert_daily_state(pool, user_id, &state).await?;
            db::discipline_guard::record_event(
                pool,
                user_id,
                None,
                day_key,
                "flatten",
                state.breach_code.as_deref(),
                "All active bots were killed and open positions flattened by Discipline Guard.",
                serde_json::json!({ "bot_ids": affected }),
            )
            .await?;
        }
    }
    Ok(affected)
}

/// Evaluate the guard and immediately flatten all active user bots on breach.
///
/// Returns `true` when a breach is active (including a breach from an earlier
/// candle today), so callers can skip order placement.
pub async fn evaluate_and_flatten(
    database: &db::Database,
    supervisor: &crate::bots::BotSupervisor,
    user_id: Uuid,
) -> Result<bool, db::error::DbError> {
    let verdict = evaluate(database, user_id, Utc::now()).await?;
    if let Verdict::Blocked { day_key, .. } = verdict {
        enforce_breach(database, supervisor, user_id, &day_key).await?;
        return Ok(true);
    }
    Ok(false)
}

/// Route-level gate: evaluate the guard and, on breach, flatten and refuse the action.
pub async fn assert_allowed(
    state: &AppState,
    user_id: Uuid,
    action: &str,
) -> Result<(), ApiError> {
    let Some(database) = state.db.as_ref() else {
        return Ok(());
    };
    let verdict = evaluate(database, user_id, Utc::now())
        .await
        .map_err(|e| ApiError::internal(format!("discipline guard check failed: {e}")))?;
    if let Verdict::Blocked { code, reason, day_key } = verdict {
        let _ = enforce_breach(database, &state.bots, user_id, &day_key).await;
        let message = format!("Blocked {action}: {reason}");
        let _ = db::discipline_guard::record_event(
            database.pool(),
            user_id,
            None,
            &day_key,
            "blocked",
            Some(&code),
            &message,
            serde_json::json!({ "action": action }),
        )
        .await;
        return Err(ApiError::coded(
            axum::http::StatusCode::FORBIDDEN,
            "DISCIPLINE_GUARD_BREACH",
            reason,
        )
        .with_details(serde_json::json!({ "code": code, "feature": "discipline_guard" })));
    }
    Ok(())
}

/// GET `/discipline-guard` -- config, current day state, and recent events.
pub async fn get_status(
    State(state): State<AppState>,
    user: UserContext,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_paid_guard(&state, user.user_id).await?;
    let database = state.db.as_ref().ok_or_else(|| ApiError::internal("database unavailable"))?;
    let config = db::discipline_guard::get_config(database.pool(), user.user_id).await
        .map_err(|e| ApiError::internal(format!("could not read guard config: {e}")))?;
    let day_key = config.as_ref().map_or_else(
        || db::discipline_guard::day_key_for(Utc::now(), 0),
        |cfg| db::discipline_guard::day_key_for(Utc::now(), cfg.daily_reset_utc_hour),
    );
    let daily = db::discipline_guard::get_daily_state(database.pool(), user.user_id, &day_key)
        .await
        .map_err(|e| ApiError::internal(format!("could not read guard state: {e}")))?;
    let events = db::discipline_guard::list_events(database.pool(), user.user_id, 50)
        .await
        .map_err(|e| ApiError::internal(format!("could not read guard events: {e}")))?;
    Ok(Json(serde_json::json!({
        "entitled": true,
        "config": config,
        "state": daily,
        "events": events,
    })))
}

/// Request body for `PUT /discipline-guard/config`.
#[derive(Debug, Deserialize)]
pub struct ConfigRequest {
    /// Whether the guard is active.
    pub enabled: bool,
    /// Maximum realized loss in R per day.
    pub daily_max_loss_r: f64,
    /// Maximum closed trades per day.
    pub max_trades_per_day: i32,
    /// Consecutive losing trades that trip the guard.
    pub max_consecutive_losses: i32,
    /// Panic detection window, in seconds.
    pub panic_window_sec: i64,
    /// Trades in the panic window that trip the guard.
    pub panic_max_trades: i32,
    /// Cool-down in seconds.
    pub cooldown_sec: i64,
    /// UTC hour of daily reset.
    pub daily_reset_utc_hour: i32,
}

impl ConfigRequest {
    fn validate(&self) -> Result<db::discipline_guard::GuardConfigInput, ApiError> {
        let check = |ok: bool, field: &str| {
            if ok {
                Ok(())
            } else {
                Err(ApiError::coded(
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                    "INVALID_GUARD_CONFIG",
                    format!("{field} is outside the allowed range"),
                ))
            }
        };
        check((0.5..=20.0).contains(&self.daily_max_loss_r), "daily_max_loss_r")?;
        check((1..=100).contains(&self.max_trades_per_day), "max_trades_per_day")?;
        check((1..=20).contains(&self.max_consecutive_losses), "max_consecutive_losses")?;
        check((60..=86_400).contains(&self.panic_window_sec), "panic_window_sec")?;
        check((1..=50).contains(&self.panic_max_trades), "panic_max_trades")?;
        check((0..=86_400).contains(&self.cooldown_sec), "cooldown_sec")?;
        check((0..=23).contains(&self.daily_reset_utc_hour), "daily_reset_utc_hour")?;
        Ok(db::discipline_guard::GuardConfigInput {
            enabled: self.enabled,
            daily_max_loss_r: self.daily_max_loss_r,
            max_trades_per_day: self.max_trades_per_day,
            max_consecutive_losses: self.max_consecutive_losses,
            panic_window_sec: self.panic_window_sec,
            panic_max_trades: self.panic_max_trades,
            cooldown_sec: self.cooldown_sec,
            daily_reset_utc_hour: self.daily_reset_utc_hour,
        })
    }
}

/// PUT `/discipline-guard/config` -- upsert the user's guard configuration.
pub async fn put_config(
    State(state): State<AppState>,
    user: UserContext,
    ApiJson(req): ApiJson<ConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_paid_guard(&state, user.user_id).await?;
    let input = req.validate()?;
    let database = state.db.as_ref().ok_or_else(|| ApiError::internal("database unavailable"))?;
    // A user cannot weaken or deactivate the guard while a breach is active.
    // Only the next daily reset unlocks them.
    if let Verdict::Blocked { code, reason, .. } = evaluate(database, user.user_id, Utc::now())
        .await
        .map_err(|e| ApiError::internal(format!("discipline guard check failed: {e}")))?
    {
        return Err(ApiError::coded(
            axum::http::StatusCode::FORBIDDEN,
            "DISCIPLINE_GUARD_BREACH",
            reason,
        )
        .with_details(serde_json::json!({ "code": code, "feature": "discipline_guard" })));
    }
    let config = db::discipline_guard::upsert_config(database.pool(), user.user_id, &input)
        .await
        .map_err(|e| ApiError::internal(format!("could not save guard config: {e}")))?;
    let day_key = db::discipline_guard::day_key_for(Utc::now(), config.daily_reset_utc_hour);
    db::discipline_guard::record_event(
        database.pool(),
        user.user_id,
        None,
        &day_key,
        if input.enabled { "activated" } else { "deactivated" },
        None,
        if input.enabled {
            "Discipline Guard activated with the configured limits."
        } else {
            "Discipline Guard deactivated."
        },
        serde_json::json!({ "limits": input.daily_max_loss_r, "max_trades": input.max_trades_per_day }),
    )
    .await
    .map_err(|e| ApiError::internal(format!("could not record guard event: {e}")))?;
    Ok(Json(serde_json::json!({ "ok": true, "config": config })))
}

/// GET `/discipline-guard/events` -- recent guard audit events.
pub async fn get_events(
    State(state): State<AppState>,
    user: UserContext,
    Query(query): Query<EventsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_paid_guard(&state, user.user_id).await?;
    let database = state.db.as_ref().ok_or_else(|| ApiError::internal("database unavailable"))?;
    let events = db::discipline_guard::list_events(
        database.pool(),
        user.user_id,
        query.limit.unwrap_or(50),
    )
    .await
    .map_err(|e| ApiError::internal(format!("could not read guard events: {e}")))?;
    Ok(Json(serde_json::json!({ "events": events })))
}

/// Query parameters for `GET /discipline-guard/events`.
#[derive(Debug, Deserialize)]
pub struct EventsQuery {
    /// Maximum number of events to return (1..=200).
    pub limit: Option<i64>,
}
