//! Deterministic, AI-free thesis engine for watched symbols.
//!
//! Runs on a timer, reads only closed candles held in memory, generates pending
//! setups from the Core Analytics scanner, draws their zones for the owning
//! user, and settles or removes them as price observes the levels. No LLM is
//! involved in any part of this module.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use auto_thesis::{
    generate_setup_with_calibration, AutoSetup, AutoSetupStatus, AutoThesisConfig,
};
use analytics_core::{Timeframe, TimeframeCalibrationObservation};
use ai_agent::{DrawingWriter, UserDrawingsSource};
use axum::extract::State;
use axum::Json;
use serde_json::json;

use crate::error::ApiError;
use crate::AppState;

const TICK: Duration = Duration::from_secs(60);
const BASE_TIMEFRAMES: [analytics_core::Timeframe; 3] = [
    analytics_core::Timeframe::H1,
    analytics_core::Timeframe::M15,
    analytics_core::Timeframe::M5,
];
const LOOKBACK: usize = 180;
const CALIBRATION_HISTORY_LIMIT: i64 = 1000;

/// Start the background thesis engine.
pub fn spawn(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(TICK);
        loop {
            timer.tick().await;
            if let Err(error) = tick_once(&state).await {
                tracing::warn!(target: "api_gateway", %error, "auto thesis tick failed");
            }
        }
    })
}

/// One deterministic scan of every enabled watch monitor.
pub async fn tick_once(state: &AppState) -> Result<usize, String> {
    let database = state
        .db
        .as_ref()
        .ok_or_else(|| "the database is not configured".to_string())?;
    let pool = database.pool();
    let monitors = db::watch::list_enabled_watch_monitors(pool)
        .await
        .map_err(|error| format!("cannot list watch monitors: {error}"))?;
    if monitors.is_empty() {
        return Ok(0);
    }

    let mut active = db::auto_setups::list_active_setups(pool)
        .await
        .map_err(|error| format!("cannot list active setups: {error}"))?;
    let history = state.windows.history();
    let config = AutoThesisConfig::default();
    let mut touched = 0usize;

    // 1. Settle existing setups from the newest closed price.
    for row in &active {
        let timeframe = row.timeframe.parse::<analytics_core::Timeframe>().unwrap_or(BASE_TIMEFRAMES[2]);
        let latest = match history.newest(&row.symbol, timeframe) {
            Some(value) => value,
            None => continue,
        };
        let bar = history
            .series(&row.symbol, timeframe)
            .range(latest, latest.saturating_add(timeframe.nanos()))
            .into_iter()
            .find(|candle| candle.open_time == latest);
        let Some(bar) = bar else {
            continue;
        };
        let mut setup = row_to_setup(row);
        let before = setup.status;
        setup.observe_price(bar.close, crate::now_ns());
        if setup.status != before && !setup.is_active() {
            let realized = realized_return(&setup);
            let status = match setup.status {
                AutoSetupStatus::Invalidated => "Invalidated",
                AutoSetupStatus::TargetReached => "TargetReached",
                AutoSetupStatus::Expired => "Expired",
                _ => "Expired",
            };
            let _ = db::auto_setups::settle_setup(
                pool,
                row.user_id,
                row.id,
                status,
                realized,
                crate::now_ns(),
            )
            .await;
            remove_setup_zones(state, row.user_id, &row.symbol).await;
            touched += 1;
        }
    }

    // 2. Generate a pending setup for each watched symbol that has none active.
    let mut watched: BTreeSet<(uuid::Uuid, String)> = BTreeSet::new();
    for monitor in &monitors {
        watched.insert((monitor.user_id, monitor.symbol.to_uppercase()));
    }
    active.retain(|row| row.status == "Pending" || row.status == "Triggered");
    let active_keys: BTreeSet<(uuid::Uuid, String)> = active
        .iter()
        .map(|row| (row.user_id, row.symbol.to_uppercase()))
        .collect();

    for (user_id, symbol) in watched {
        if active_keys.contains(&(user_id, symbol.clone())) {
            continue;
        }
        state.bots.ensure_feed_for(&symbol);
        let mut series = Vec::with_capacity(BASE_TIMEFRAMES.len());
        for timeframe in BASE_TIMEFRAMES {
            let candles = history.series(&symbol, timeframe).range(0, crate::now_ns());
            if candles.is_empty() {
                break;
            }
            series.push((timeframe, candles));
        }
        if series.len() != BASE_TIMEFRAMES.len() {
            continue;
        }
        let observed_at = series
            .iter()
            .filter_map(|(timeframe, candles)| {
                candles
                    .last()
                    .map(|candle| candle.open_time.saturating_add(timeframe.nanos()))
            })
            .max()
            .unwrap_or_else(crate::now_ns);
        let calibration_observations = match db::list_settled_core_predictions(
            pool,
            user_id,
            &symbol,
            "statistical",
            "1.0",
            CALIBRATION_HISTORY_LIMIT,
        )
        .await
        {
            Ok(rows) => rows
                .into_iter()
                .filter_map(|row| match (
                    row.timeframe.parse::<Timeframe>(),
                    row.hit,
                ) {
                    (Ok(timeframe), Some(outcome)) => Some(TimeframeCalibrationObservation {
                        timeframe,
                        score: row.evidence_strength,
                        outcome,
                    }),
                    (Err(error), _) => {
                        tracing::warn!(
                            target: "api_gateway",
                            %error,
                            stored_timeframe = %row.timeframe,
                            %symbol,
                            "ignoring prediction with unsupported timeframe during thesis calibration"
                        );
                        None
                    }
                    (Ok(_), None) => {
                        tracing::warn!(
                            target: "api_gateway",
                            prediction_id = %row.id,
                            %symbol,
                            "ignoring settled prediction without an outcome during thesis calibration"
                        );
                        None
                    }
                })
                .collect(),
            Err(error) => {
                tracing::warn!(
                    target: "api_gateway",
                    %error,
                    %symbol,
                    "thesis calibration history unavailable"
                );
                Vec::new()
            }
        };
        let Some(setup) = generate_setup_with_calibration(
            &symbol,
            &series,
            observed_at,
            &config,
            &calibration_observations,
        ) else {
            continue;
        };
        let stored = match db::auto_setups::insert_setup(
            pool,
            user_id,
            &db::NewAutoSetup {
                symbol: symbol.clone(),
                timeframe: setup.timeframe.to_string(),
                direction: setup.direction.clone(),
                entry_low: setup.entry_low,
                entry_high: setup.entry_high,
                stop_low: setup.stop_low,
                stop_high: setup.stop_high,
                target_low: setup.target_low,
                target_high: setup.target_high,
                confidence: setup.confidence,
                evidence: json!(setup.evidence),
                generated_at: setup.generated_at_ns,
                expires_at: setup.expires_at_ns,
            },
        )
        .await
        {
            Ok(row) => row,
            Err(error) => {
                tracing::warn!(target: "api_gateway", %error, %symbol, "could not store auto setup");
                continue;
            }
        };
        draw_setup_zones(state, user_id, &symbol, &setup).await;
        let _ = stored;
        touched += 1;
    }

    Ok(touched)
}

fn row_to_setup(row: &db::auto_setups::AutoSetupRow) -> AutoSetup {
    AutoSetup {
        symbol: row.symbol.clone(),
        timeframe: row.timeframe.parse().unwrap_or(BASE_TIMEFRAMES[2]),
        direction: row.direction.clone(),
        entry_low: row.entry_low,
        entry_high: row.entry_high,
        stop_low: row.stop_low,
        stop_high: row.stop_high,
        target_low: row.target_low,
        target_high: row.target_high,
        confidence: row.confidence,
        evidence: row.evidence.as_array().cloned().unwrap_or_default().into_iter()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect(),
        generated_at_ns: row.generated_at,
        expires_at_ns: row.expires_at,
        status: match row.status.as_str() {
            "Triggered" => AutoSetupStatus::Triggered,
            "Invalidated" => AutoSetupStatus::Invalidated,
            "TargetReached" => AutoSetupStatus::TargetReached,
            "Expired" => AutoSetupStatus::Expired,
            _ => AutoSetupStatus::Pending,
        },
    }
}

fn realized_return(setup: &AutoSetup) -> f64 {
    let entry = (setup.entry_low + setup.entry_high) / 2.0;
    if entry <= 0.0 {
        return 0.0;
    }
    match setup.status {
        AutoSetupStatus::TargetReached => {
            let target = (setup.target_low + setup.target_high) / 2.0;
            if setup.direction == "Bullish" {
                target / entry - 1.0
            } else {
                1.0 - target / entry
            }
        }
        AutoSetupStatus::Invalidated => {
            let stop = (setup.stop_low + setup.stop_high) / 2.0;
            if setup.direction == "Bullish" {
                stop / entry - 1.0
            } else {
                1.0 - stop / entry
            }
        }
        _ => 0.0,
    }
}

async fn remove_setup_zones(state: &AppState, user_id: uuid::Uuid, symbol: &str) {
    let Some(database) = state.db.as_ref() else {
        return;
    };
    let source = crate::market_data::DbUserDrawings::new(Arc::clone(database));
    if let Ok(drawings) = source.drawings(&user_id.to_string(), symbol).await {
        for drawing in drawings {
            if drawing.label.as_deref().is_some_and(|label| label.starts_with("auto ")) {
                if let Some(id) = drawing.id {
                    let writer = crate::market_data::DbDrawingWriter::new(Arc::clone(database));
                    let _ = writer.delete(&user_id.to_string(), symbol, &id).await;
                }
            }
        }
    }
}

async fn draw_setup_zones(
    state: &AppState,
    user_id: uuid::Uuid,
    symbol: &str,
    setup: &AutoSetup,
) {
    let Some(database) = state.db.as_ref() else {
        return;
    };
    remove_setup_zones(state, user_id, symbol).await;
    let writer = crate::market_data::DbDrawingWriter::new(Arc::clone(database));
    let now_ms = crate::now_ns() as f64 / 1_000_000.0;
    // Start at the current bar so the zone contains no already-traded candles.
    let past = now_ms;
    let future = now_ms + 24.0 * 300.0 * 1000.0;
    let (aligned, opposite) = if setup.direction == "Bullish" {
        ("demand_zone", "supply_zone")
    } else {
        ("supply_zone", "demand_zone")
    };
    for (kind, low, high, label) in [
        (opposite, setup.stop_low, setup.stop_high, "auto STOPLOSS"),
        (aligned, setup.entry_low, setup.entry_high, "auto ENTRY"),
        ("take_profit_zone", setup.target_low, setup.target_high, "auto TAKE PROFIT"),
    ] {
        let drawing = ai_agent::user_drawings::NewAgentDrawing {
            kind: kind.into(),
            label: Some(label.into()),
            points: vec![
                ai_agent::user_drawings::AgentPoint::at(past, low),
                ai_agent::user_drawings::AgentPoint::at(future, high),
            ],
            provenance: Some(ai_agent::user_drawings::DrawingProvenance {
                confidence: Some(setup.confidence.clamp(0.0, 1.0)),
                reason: Some("auto-generated from watchlist by deterministic Core Analytics".into()),
            }),
        };
        if let Err(error) = writer.create(&user_id.to_string(), symbol, &drawing).await {
            tracing::warn!(target: "api_gateway", %error, %symbol, "could not draw auto setup zone");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(status: &str, direction: &str) -> db::auto_setups::AutoSetupRow {
        db::auto_setups::AutoSetupRow {
            id: uuid::Uuid::new_v4(),
            user_id: uuid::Uuid::new_v4(),
            symbol: "BTCUSDT".into(),
            timeframe: "5m".into(),
            direction: direction.into(),
            entry_low: 100.0,
            entry_high: 101.0,
            stop_low: 98.0,
            stop_high: 98.0,
            target_low: 104.0,
            target_high: 105.0,
            confidence: 0.7,
            evidence: json!(["level 1 passed"]),
            generated_at: 1_000_000_000,
            expires_at: 2_000_000_000,
            status: status.into(),
            settled_at: None,
            realized_return: None,
        }
    }

    #[test]
    fn stored_rows_convert_to_lifecycle_setups() {
        let setup = row_to_setup(&row("Pending", "Bullish"));
        assert_eq!(setup.status, AutoSetupStatus::Pending);
        assert!(setup.is_active());
        assert_eq!(setup.evidence, vec!["level 1 passed".to_string()]);
    }

    #[test]
    fn realized_return_uses_the_right_side_for_shorts() {
        let mut long = row_to_setup(&row("TargetReached", "Bullish"));
        long.status = AutoSetupStatus::TargetReached;
        assert!(realized_return(&long) > 0.0);

        let mut short = row_to_setup(&row("TargetReached", "Bearish"));
        short.status = AutoSetupStatus::TargetReached;
        short.target_low = 96.0;
        short.target_high = 97.0;
        assert!(realized_return(&short) > 0.0);
    }
}

/// Query type for `GET /auto-setups`.
#[derive(Debug, serde::Deserialize)]
pub struct AutoSetupsQuery {
    /// Filter by symbol.
    pub symbol: Option<String>,
    /// Only active setups.
    pub active: Option<bool>,
    /// Row limit.
    pub limit: Option<i64>,
}

/// List the asking user's auto-generated setups.
pub async fn list_auto_setups(
    State(state): State<AppState>,
    user: crate::auth::UserContext,
    axum::extract::Query(query): axum::extract::Query<AutoSetupsQuery>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    let database = state
        .db
        .as_ref()
        .ok_or_else(|| ApiError::unavailable("the database is not configured"))?;
    let rows = db::auto_setups::list_setups(
        database.pool(),
        user.user_id,
        query.symbol.as_deref(),
        query.active.unwrap_or(false),
        query.limit.unwrap_or(50).clamp(1, 200),
    )
    .await?;
    Ok(axum::Json(json!({"setups": rows})))
}

/// Force one deterministic scan of the caller's watched symbols.
pub async fn refresh_auto_setups(
    State(state): State<AppState>,
    _user: crate::auth::UserContext,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    let touched = tick_once(&state).await.map_err(ApiError::internal)?;
    Ok(axum::Json(json!({"scanned": touched})))
}
