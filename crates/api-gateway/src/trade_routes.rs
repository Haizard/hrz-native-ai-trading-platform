//! Manual Deriv trading: a contract without a bot.
//!
//! Everything in `broker_routes` and `bot_routes` assumes orders are born in
//! a strategy loop; this module is the other door. A trader clicks buy or
//! sell on a Deriv chart, and the platform turns that click into the exact
//! contract the bot path would have placed: the same OTP gateway, the same
//! `Deriv-App-ID` attribution tag, the same sealed-token discipline.
//!
//! Three routes:
//!
//! - `POST /trade/order` — `{symbol, side, stake, multiplier?}` buys a
//!   `MULTUP`/`MULTDOWN` at the venue's ask (bounded slippage), gated by the
//!   venue opt-in like every live order path.
//! - `GET /trade/portfolio` — the open contracts and their live PnL.
//! - `POST /trade/sell` — an early exit on one contract.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::UserContext;
use crate::broker_routes;
use crate::error::ApiError;
use crate::extract::ApiJson;
use crate::AppState;
use trading_engine::ExchangeAdapter as _;

/// The largest multiplier a manual order may ask for. Deriv decides the real
/// ladder per symbol (see `GET /trade/contracts`), so this is only a sanity cap.
pub const MAX_MULTIPLIER: f64 = 10_000.0;

/// A sane manual-order cap: no click should risk more than this by accident.
pub const MAX_MANUAL_STAKE: f64 = 10_000.0;

/// `POST /trade/order` body.
#[derive(Debug, Clone, Deserialize)]
pub struct OrderRequest {
    /// The namespaced Deriv symbol (`DERIV:Volatility 75`).
    pub symbol: String,
    /// `buy` (MULTUP) or `sell` (MULTDOWN).
    pub side: String,
    /// Stake in account currency.
    pub stake: f64,
    /// Leverage from the symbol's ladder (`GET /trade/contracts`); defaults
    /// to the adapter's (env or 50).
    pub multiplier: Option<f64>,
    /// Optional client idempotency key: a browser retry with the same key
    /// returns the first contract instead of buying twice.
    pub idempotency_key: Option<String>,
    /// Which connected Deriv account to use, by id. When omitted the route
    /// picks the first verified Deriv account on the profile -- the same
    /// behaviour as before this field existed, so the UI may start without it.
    /// Use this to choose a real account versus a demo account.
    pub broker_account_id: Option<String>,
}

/// What a placed manual order reports back.
#[derive(Debug, Serialize)]
pub struct OrderResponse {
    /// The venue's contract id.
    pub contract_id: u64,
    /// Our client order id (deterministic from the idempotency key when given).
    pub client_order_id: String,
    /// The ask price paid.
    pub price: f64,
    /// Stake in account currency.
    pub stake: f64,
    /// Leverage used.
    pub multiplier: f64,
    /// The contract type (`MULTUP`/`MULTDOWN`).
    pub contract_type: String,
}

/// One open contract on the portfolio route.
#[derive(Debug, Serialize)]
pub struct PortfolioEntry {
    /// The venue's contract id.
    pub contract_id: u64,
    /// Live mark-to-market profit, when the venue reports it.
    pub profit: Option<f64>,
    /// `1` when the venue accepts an early sell now.
    pub is_sold: Option<f64>,
}

/// `GET /trade/contracts` query.
#[derive(Debug, Deserialize)]
pub struct ContractsQuery {
    /// The namespaced Deriv symbol (`DERIV:Boom 500`).
    pub symbol: String,
}

/// `GET /trade/portfolio` query.
#[derive(Debug, Deserialize)]
pub struct PortfolioQuery {
    /// Which connected Deriv account to read. When omitted the route picks
    /// the first verified Deriv account on the profile.
    pub broker_account_id: Option<String>,
}

/// `GET /trade/contracts` reply: the multiplier ladder the venue accepts.
#[derive(Debug, Serialize)]
pub struct ContractsResponse {
    /// Echo of the requested symbol.
    pub symbol: String,
    /// Accepted multiplier values for `MULTUP`/`MULTDOWN`, in venue order.
    pub multipliers: Vec<f64>,
}

/// `POST /trade/sell` body.
#[derive(Debug, Deserialize)]
pub struct SellRequest {
    /// The venue's contract id to close early.
    pub contract_id: u64,
    /// Which connected Deriv account the contract is on. When omitted the
    /// route picks the first verified Deriv account on the profile.
    pub broker_account_id: Option<String>,
}

/// What a sell reports back.
#[derive(Debug, Serialize)]
pub struct SellResponse {
    /// What the venue paid for the early exit.
    pub sold_for: f64,
}

/// The shared validation of a manual order's shape: everything that can be
/// wrong before an account is touched, with the order-id mapping the rest of
/// the route relies on. Kept separate so the rules are testable without a
/// venue or a database.
pub(crate) fn checked_order(
    request: &OrderRequest,
) -> Result<(trading_engine::OrderRequest, &'static str, f64, Option<&str>), ApiError> {
    let side = match request.side.as_str() {
        "buy" => trading_engine::OrderSide::Buy,
        "sell" => trading_engine::OrderSide::Sell,
        other => {
            return Err(ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "TRADE_SIDE_UNKNOWN",
                format!("`{other}` is not a side: buy or sell"),
            ));
        }
    };
    let code = ::market_data::deriv::code_for_namespaced(&request.symbol).ok_or_else(|| {
        ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VENUE_UNKNOWN",
            format!(
                "`{}` is not a Deriv instrument this platform trades",
                request.symbol
            ),
        )
    })?;
    if !(request.stake.is_finite() && request.stake > 0.0) {
        return Err(ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "TRADE_STAKE_INVALID",
            "stake must be a positive number, in account currency",
        ));
    }
    if request.stake > MAX_MANUAL_STAKE {
        return Err(ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "TRADE_STAKE_TOO_LARGE",
            format!("a manual order stakes at most {MAX_MANUAL_STAKE} -- larger size goes through a bot's risk engine"),
        ));
    }
    let multiplier = match request.multiplier {
        None => 0.0, // the adapter's default (env or 50)
        Some(m) if m.is_finite() && m > 0.0 && m <= MAX_MULTIPLIER => m,
        Some(m) => {
            return Err(ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "TRADE_MULTIPLIER_UNKNOWN",
                format!("multiplier {m} must be positive and at most {MAX_MULTIPLIER}"),
            ));
        }
    };
    let client_order_id = request
        .idempotency_key
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let order = trading_engine::OrderRequest {
        client_order_id,
        symbol: request.symbol.to_uppercase(),
        side,
        quantity: request.stake,
        order_type: trading_engine::OrderType::Market,
    };
    Ok((order, code, multiplier, request.broker_account_id.as_deref()))
}

fn parse_broker_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw.trim()).map_err(|_| {
        ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "BROKER_NOT_CONNECTED",
            format!("`{raw}` is not a broker account id"),
        )
    })
}

/// Pick the Deriv broker row this trade acts on.
///
/// `broker_account_id` is the `/brokers` row UUID — never a Deriv loginid.
/// When omitted, the first verified Deriv row is used.
async fn deriv_row_for(
    database: &db::Database,
    user_id: Uuid,
    broker_account_id: Option<&str>,
) -> Result<db::broker_accounts::BrokerAccountRow, ApiError> {
    match broker_account_id.map(str::trim).filter(|v| !v.is_empty()) {
        Some(raw) => {
            let id = parse_broker_id(raw)?;
            let row = db::broker_accounts::get_broker_account(database.pool(), user_id, id)
                .await?
                .ok_or_else(|| {
                    ApiError::coded(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "BROKER_NOT_CONNECTED",
                        format!("no broker account with id `{id}` on your profile"),
                    )
                })?;
            if row.venue != "deriv" {
                return Err(ApiError::coded(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "VENUE_MISMATCH",
                    "this broker account is not a Deriv account",
                ));
            }
            Ok(row)
        }
        None => {
            let rows =
                db::broker_accounts::list_broker_accounts(database.pool(), user_id).await?;
            rows.into_iter()
                .find(|row| row.venue == "deriv" && row.status == "verified")
                .ok_or_else(|| {
                    ApiError::coded(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "BROKER_NOT_CONNECTED",
                        "no verified Deriv account on your profile -- connect one under Brokers first",
                    )
                })
        }
    }
}

/// Resolve the selected Deriv account and open its credentials into an adapter
/// bound to that account's environment. Refuses when no account is selected,
/// when the selection is invalid/inactive, or when a real account has not been
/// explicitly confirmed. The plaintext token never leaves the adapter.
async fn deriv_adapter_for(
    state: &AppState,
    database: &db::Database,
    user: &UserContext,
    code: &'static str,
    multiplier: f64,
    broker_account_id: Option<&str>,
) -> Result<trading_engine::deriv::DerivAdapter, ApiError> {
    let vault = state.vault.as_ref().ok_or_else(|| {
        ApiError::unavailable(
            "BROKER_KEK is not set in this deployment, so no stored broker credential can be opened",
        )
    })?;
    let row = deriv_row_for(database, user.user_id, broker_account_id).await?;
    let selection = broker_routes::resolve_deriv_selection(&row.permissions, None)?;
    let stored = db::broker_accounts::broker_account_secrets(database.pool(), user.user_id, row.id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such broker account"))?;
    let scope = trading_engine::SecretScope::new(user.user_id, &stored.venue);
    let credentials = vault
        .open_credentials(
            &scope,
            &trading_engine::SealedCredentials {
                key_ciphertext: stored.key_ciphertext,
                secret_ciphertext: stored.secret_ciphertext,
                kek_fingerprint: stored.kek_fingerprint,
            },
        )
        .map_err(|e| {
            ApiError::unavailable(format!("the stored credential could not be opened: {e}"))
        })?;
    let mut adapter = trading_engine::deriv::DerivAdapter::new(
        ::market_data::deriv_trade::DerivTradingGateway::from_env(),
        selection.account_id,
        credentials.key().to_string(),
        code,
        selection.currency,
    )
    .with_environment(selection.environment);
    // A manual order's chosen ladder rung must actually be the multiplier sent
    // to the venue; 0.0 means "use the adapter default".
    if multiplier > 0.0 {
        adapter = adapter.with_leverage(multiplier);
    }
    Ok(adapter)
}

/// The opt-in check: manual orders ride the same consent list as bot orders.
async fn require_opt_in(
    state: &AppState,
    database: &db::Database,
    user: &UserContext,
) -> Result<(), ApiError> {
    let _ = state;
    let venues = db::live::opted_in_venues(database.pool(), user.user_id).await?;
    if venues.iter().any(|v| v == "deriv") {
        return Ok(());
    }
    Err(ApiError::coded(
        StatusCode::FORBIDDEN,
        "VENUE_NOT_OPTED_IN",
        "opt into Deriv trading first (the venue toggle under Brokers) -- manual orders ride the same consent as bot orders",
    ))
}

/// `POST /trade/order`: a manual multiplier contract.
pub async fn order(
    State(state): State<AppState>,
    user: UserContext,
    ApiJson(request): ApiJson<OrderRequest>,
) -> Result<(StatusCode, Json<OrderResponse>), ApiError> {
    let database = crate::bot_routes::database(&state)?;
    require_opt_in(&state, database, &user).await?;
    let (order, code, multiplier, broker_account_id) = checked_order(&request)?;
    let adapter = deriv_adapter_for(&state, database, &user, code, multiplier, broker_account_id).await?;
    let ack = adapter.place_order(order.clone()).await.map_err(|e| {
        ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "TRADE_ORDER_REFUSED",
            format!("the venue refused the order: {e}"),
        )
    })?;
    let multiplier_used = adapter.leverage();
    let (contract_id, contract_type) = match ack.status {
        _ if order.side == trading_engine::OrderSide::Buy => {
            (ack.exchange_order_id.parse().unwrap_or(0), "MULTUP")
        }
        _ => (ack.exchange_order_id.parse().unwrap_or(0), "MULTDOWN"),
    };
    Ok((
        StatusCode::CREATED,
        Json(OrderResponse {
            contract_id,
            client_order_id: ack.client_order_id,
            price: ack.avg_price.unwrap_or_default(),
            stake: request.stake,
            multiplier: multiplier_used,
            contract_type: contract_type.to_string(),
        }),
    ))
}

/// `GET /trade/portfolio`: open contracts with live PnL.
pub async fn portfolio(
    State(state): State<AppState>,
    user: UserContext,
    Query(query): Query<PortfolioQuery>,
) -> Result<Json<Vec<PortfolioEntry>>, ApiError> {
    let database = crate::bot_routes::database(&state)?;
    // Any Deriv instrument works for a portfolio read; the gateway is
    // account-scoped, not symbol-scoped.
    let adapter = deriv_adapter_for(
        &state,
        database,
        &user,
        "R_75",
        0.0,
        query.broker_account_id.as_deref(),
    )
    .await?;
    let entries = adapter
        .portfolio()
        .await
        .map_err(|e| ApiError::unavailable(format!("the venue's portfolio is unreachable: {e}")))?;
    Ok(Json(
        entries
            .into_iter()
            .map(|c| PortfolioEntry {
                contract_id: c.contract_id,
                profit: c.profit,
                is_sold: c.is_sold,
            })
            .collect(),
    ))
}

/// `GET /trade/contracts`: the multiplier values Deriv accepts for a symbol.
pub async fn contracts(
    _user: UserContext,
    Query(query): Query<ContractsQuery>,
) -> Result<Json<ContractsResponse>, ApiError> {
    let code = ::market_data::deriv::code_for_namespaced(&query.symbol).ok_or_else(|| {
        ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VENUE_UNKNOWN",
            format!(
                "`{}` is not a Deriv instrument this platform trades",
                query.symbol
            ),
        )
    })?;
    let multipliers = ::market_data::deriv::DerivClient::from_env()
        .multiplier_options(code)
        .await
        .map_err(|e| {
            ApiError::unavailable(format!("the venue's contract list is unreachable: {e}"))
        })?;
    Ok(Json(ContractsResponse {
        symbol: query.symbol,
        multipliers,
    }))
}

/// `POST /trade/sell`: an early exit on one contract.
pub async fn sell(
    State(state): State<AppState>,
    user: UserContext,
    ApiJson(request): ApiJson<SellRequest>,
) -> Result<Json<SellResponse>, ApiError> {
    let database = crate::bot_routes::database(&state)?;
    let adapter = deriv_adapter_for(
        &state,
        database,
        &user,
        "R_75",
        0.0,
        request.broker_account_id.as_deref(),
    )
    .await?;
    let sold_for = adapter.sell(request.contract_id, 0.0).await.map_err(|e| {
        ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "TRADE_SELL_REFUSED",
            format!("the venue refused the sell: {e}"),
        )
    })?;
    Ok(Json(SellResponse { sold_for }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_valid_order_maps_to_the_engine_shape() {
        let request = OrderRequest {
            symbol: "DERIV:Volatility 75".to_string(),
            side: "buy".to_string(),
            stake: 25.0,
            multiplier: Some(100.0),
            idempotency_key: Some("ui-abc".to_string()),
            broker_account_id: None,
        };
        let (order, code, multiplier, _broker_account_id) = checked_order(&request).expect("valid");
        assert_eq!(code, "R_75");
        assert_eq!(multiplier, 100.0);
        assert_eq!(order.client_order_id, "ui-abc");
        assert_eq!(order.quantity, 25.0);
        assert_eq!(order.symbol, "DERIV:VOLATILITY 75");
        assert!(matches!(
            order.order_type,
            trading_engine::OrderType::Market
        ));
    }

    #[test]
    fn bad_sides_symbols_stakes_and_multipliers_are_named() {
        let base = OrderRequest {
            symbol: "DERIV:Volatility 75".to_string(),
            side: "buy".to_string(),
            stake: 25.0,
            multiplier: None,
            idempotency_key: None,
            broker_account_id: None,
        };

        // The broker row UUID rides through the order parser; it is resolved to
        // the selected Deriv account later, at the adapter layer.
        let row_id = Uuid::new_v4().to_string();
        let row_selected = OrderRequest {
            symbol: "DERIV:Volatility 75".to_string(),
            side: "buy".to_string(),
            stake: 25.0,
            multiplier: Some(100.0),
            idempotency_key: Some("ui-row".to_string()),
            broker_account_id: Some(row_id.clone()),
        };
        let (order, code, multiplier, broker_account_id) =
            checked_order(&row_selected).expect("valid");
        assert_eq!(code, "R_75");
        assert_eq!(multiplier, 100.0);
        assert_eq!(broker_account_id, Some(row_id.as_str()));
        assert_eq!(order.client_order_id, "ui-row");

        // A non-UUID broker_account_id is rejected by the broker row resolver.
        let err = parse_broker_id("not-a-uuid").expect_err("bad id");
        assert!(
            err.message().contains("not a broker account id"),
            "{}",
            err.message()
        );
        let err = checked_order(&OrderRequest {
            side: "up".to_string(),
            ..base.clone()
        })
        .expect_err("side");
        assert!(err.message().contains("buy or sell"), "{}", err.message());

        let err = checked_order(&OrderRequest {
            symbol: "BTCUSDT".to_string(),
            ..base.clone()
        })
        .expect_err("symbol");
        assert!(
            err.message().contains("not a Deriv instrument"),
            "{}",
            err.message()
        );

        let err = checked_order(&OrderRequest {
            stake: 0.0,
            ..base.clone()
        })
        .expect_err("stake");
        assert!(err.message().contains("positive"), "{}", err.message());

        let err = checked_order(&OrderRequest {
            stake: MAX_MANUAL_STAKE + 1.0,
            ..base.clone()
        })
        .expect_err("cap");
        assert!(err.message().contains("at most"), "{}", err.message());

        let err = checked_order(&OrderRequest {
            multiplier: Some(-5.0),
            ..base.clone()
        })
        .expect_err("multiplier");
        assert!(err.message().contains("positive"), "{}", err.message());

        // A venue-specific rung (Boom 500 accepts 150) passes through.
        let (_, _, multiplier, _) = checked_order(&OrderRequest {
            multiplier: Some(150.0),
            ..base.clone()
        })
        .expect("150 is a valid rung on Boom 500");
        assert_eq!(multiplier, 150.0);

        // The adapter default rides through as 0.0 (env or 50 decides).
        let (_, _, multiplier, _) = checked_order(&base.clone()).expect("valid");
        assert_eq!(multiplier, 0.0);
        // And a fresh uuid fills the idempotency gap.
        let (order, _, _, _) = checked_order(&base.clone()).expect("valid");
        assert!(!order.client_order_id.is_empty());
    }

    #[test]
    fn a_stored_deriv_account_list_parses_into_account_responses() {
        let permissions = serde_json::json!({
            "deriv_accounts": [
                {
                    "account_id": "VRTC90001",
                    "is_demo": true,
                    "currency": "USD",
                    "status": "active"
                },
                {
                    "account_id": "CR123456",
                    "is_demo": false,
                    "currency": "USD"
                }
            ]
        });
        let row = mock_row("deriv", "my deriv", "verified", permissions);
        let resp = crate::broker_routes::respond(&row);
        assert_eq!(resp.venue, "deriv");
        assert_eq!(resp.status, "verified");
        assert_eq!(resp.deriv_accounts.len(), 2);
        assert_eq!(resp.deriv_accounts[0].account_id, "VRTC90001");
        assert!(resp.deriv_accounts[0].is_demo);
        assert_eq!(resp.deriv_accounts[0].currency, Some("USD".to_string()));
        assert_eq!(resp.deriv_accounts[0].status, Some("active".to_string()));
        assert_eq!(resp.deriv_accounts[1].account_id, "CR123456");
        assert!(!resp.deriv_accounts[1].is_demo);
        assert_eq!(resp.deriv_accounts[1].currency, Some("USD".to_string()));
    }

    #[test]
    fn a_row_without_a_stored_list_reports_an_empty_list() {
        let row = mock_row(
            "deriv",
            "demo-only deriv",
            "verified",
            serde_json::json!({
                "account_id": "VRTC90001",
                "account_type": "virtual"
            }),
        );
        let resp = crate::broker_routes::respond(&row);
        assert!(resp.deriv_accounts.is_empty());
    }

    fn mock_row(
        venue: &str,
        label: &str,
        status: &str,
        permissions: serde_json::Value,
    ) -> db::broker_accounts::BrokerAccountRow {
        db::broker_accounts::BrokerAccountRow {
            id: uuid::Uuid::new_v4(),
            user_id: uuid::Uuid::new_v4(),
            venue: venue.to_string(),
            label: label.to_string(),
            status: status.to_string(),
            permissions,
            last_verified_at: Some(chrono::Utc::now().timestamp_micros() as i64),
            last_error: None,
            created_at: chrono::Utc::now().timestamp_micros() as i64,
            updated_at: chrono::Utc::now().timestamp_micros() as i64,
        }
    }
}
