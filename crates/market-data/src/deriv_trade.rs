//! Deriv contract **execution**: the OTP-authenticated trading gateway and
//! the multiplier-contract lifecycle.
//!
//! Data (`deriv.rs`) and trading (this file) are separate on purpose: market
//! data is public and needs no account, while everything here runs on a
//! user's own token -- OTP-issued, trade-scoped, and carrying the platform's
//! `Deriv-App-ID` on every call, which is the attribution tag the partner
//! commission rides on (Track 2). The flow, exactly as Deriv's docs spell it:
//!
//! 1. `POST /trading/v1/options/accounts/{accountId}/otp` with
//!    `Authorization: Bearer <PAT>` and `Deriv-App-ID` → one-time trading WS
//!    URL (`.../ws/real?otp=...` or `.../ws/demo?otp=...`).
//! 2. On that socket: `balance`, `proposal` (a price quote), `buy` (with the
//!    proposal id), `portfolio` / `proposal_open_contract` (monitoring),
//!    `sell` (early exit). Requests correlate by `req_id`.
//!
//! The contract model is honest about what a multiplier IS: leveraged PnL on
//! the underlying move, loss capped at the stake with a stop-out, take-profit
//! and stop-loss as absolute limit orders -- not a spot position.

use analytics_core::types::Candle;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio_tungstenite::tungstenite::Message;

use crate::MarketDataError;

/// The REST base for the OTP call.
pub const DERIV_REST_URL: &str = "https://api.derivws.com";

/// One price-proposal request, multiplier-flavored (the platform's first
/// contract family). Rise/fall (`CALL`/`PUT`) fits the same shape with
/// `contract_type` and duration instead of `multiplier`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposalParams {
    /// `MULTUP` or `MULTDOWN` for multipliers.
    pub contract_type: String,
    /// The Deriv code (`R_75`); the field is `underlying_symbol` on the wire.
    pub underlying_symbol: String,
    /// Stake in account currency.
    pub amount: f64,
    /// Account currency (`USD` for most).
    pub currency: String,
    /// The leverage for multipliers (10, 20, 50, 100, 200...).
    pub multiplier: Option<f64>,
    /// Duration + unit for expiry contracts (omit both for multipliers,
    /// which run until sold or stopped out).
    pub duration: Option<u64>,
    /// See `duration`.
    pub duration_unit: Option<String>,
    /// Absolute take-profit price, in `limit_order`.
    pub take_profit: Option<f64>,
    /// Absolute stop-loss price, in `limit_order`.
    pub stop_loss: Option<f64>,
}

impl ProposalParams {
    /// A multiplier proposal (`MULTUP`/`MULTDOWN`).
    #[must_use]
    pub fn multiplier_up(symbol: &str, stake: f64, leverage: f64, currency: &str) -> Self {
        Self {
            contract_type: "MULTUP".to_string(),
            underlying_symbol: symbol.to_string(),
            amount: stake,
            currency: currency.to_string(),
            multiplier: Some(leverage),
            duration: None,
            duration_unit: None,
            take_profit: None,
            stop_loss: None,
        }
    }

    /// The inverse multiplier (`MULTDOWN`).
    #[must_use]
    pub fn multiplier_down(symbol: &str, stake: f64, leverage: f64, currency: &str) -> Self {
        Self {
            contract_type: "MULTDOWN".to_string(),
            ..Self::multiplier_up(symbol, stake, leverage, currency)
        }
    }

    /// The JSON body of the `proposal` call.
    #[must_use]
    pub fn to_request(&self, req_id: u64) -> serde_json::Value {
        let mut req = serde_json::json!({
            "proposal": 1,
            "amount": self.amount,
            "basis": "stake",
            "contract_type": self.contract_type,
            "currency": self.currency,
            "underlying_symbol": self.underlying_symbol,
            "req_id": req_id,
        });
        if let Some(m) = self.multiplier {
            req["multiplier"] = serde_json::json!(m);
        }
        if let (Some(d), Some(u)) = (self.duration, &self.duration_unit) {
            req["duration"] = serde_json::json!(d);
            req["duration_unit"] = serde_json::json!(u);
        }
        if self.take_profit.is_some() || self.stop_loss.is_some() {
            let mut limit = serde_json::Map::new();
            if let Some(tp) = self.take_profit {
                limit.insert("take_profit".to_string(), serde_json::json!(tp));
            }
            if let Some(sl) = self.stop_loss {
                limit.insert("stop_loss".to_string(), serde_json::json!(sl));
            }
            req["limit_order"] = serde_json::Value::Object(limit);
        }
        req
    }
}

/// The venue's answer to `proposal`: the id `buy` consumes and the ask price.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Proposal {
    /// Proposal id (`buy: <id>`).
    pub id: String,
    /// The ask price (what the contract costs now, commission embedded).
    pub ask_price: f64,
    /// The quoted payout (for expiry contracts), when reported.
    #[serde(default)]
    pub payout: Option<f64>,
}

/// The venue's answer to `buy`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Purchase {
    /// The contract id (monitoring and selling key on it).
    pub contract_id: u64,
    /// What was actually paid.
    #[serde(default)]
    pub purchase_price: Option<f64>,
    /// The venue's balance after the purchase, when reported.
    #[serde(default)]
    pub balance_after: Option<f64>,
}

/// One live contract from `portfolio` / `proposal_open_contract`.
///
/// Deriv's portfolio payload carries the contract's identity and entry data as
/// well as mark-to-market PnL. The UI needs those fields to show open orders
/// on the chart and in the terminal, so they are kept here instead of reducing
/// the portfolio to `{contract_id, profit}`. Every field after `contract_id`
/// is optional because other calls (and older replies) return partial shapes.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct OpenContract {
    /// The contract id.
    #[serde(deserialize_with = "deserialize_u64_flexible")]
    pub contract_id: u64,
    /// Current mark-to-market profit, when reported.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub profit: Option<f64>,
    /// `1` when the venue reports the contract sold (legacy flag).
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub is_sold: Option<f64>,
    /// `1` when the venue will accept an early sell right now.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub is_valid_to_sell: Option<f64>,
    /// The Deriv instrument code (`R_75`, `frxEURUSD`), when reported.
    #[serde(default)]
    pub symbol: Option<String>,
    /// `MULTUP`, `MULTDOWN`, or another venue contract type.
    #[serde(default)]
    pub contract_type: Option<String>,
    /// What the contract cost to open (stake / ask price).
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub buy_price: Option<f64>,
    /// What the venue would pay to buy the contract back now, when reported.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub sell_price: Option<f64>,
    /// Underlying spot at entry -- the price a chart should mark.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub entry_spot: Option<f64>,
    /// Some replies call the entry tick `entry_tick` instead.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub entry_tick: Option<f64>,
    /// Underlying spot now, when reported.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub current_spot: Option<f64>,
    /// Multiplier / leverage chosen for this contract, when reported.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub multiplier: Option<f64>,
    /// Purchase time, unix seconds, when reported.
    #[serde(default, deserialize_with = "deserialize_optional_i64")]
    pub purchase_time: Option<i64>,
    /// Start time, unix seconds, when reported.
    #[serde(default, deserialize_with = "deserialize_optional_i64")]
    pub date_start: Option<i64>,
    /// Account currency, when reported.
    #[serde(default)]
    pub currency: Option<String>,
    /// The venue's human-readable contract description.
    #[serde(default)]
    pub longcode: Option<String>,
    /// The venue's short display name, when reported.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Bid / early-sell price alias some replies use instead of `sell_price`.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub bid_price: Option<f64>,
    /// Expiry time, unix seconds, when the venue reports one.
    #[serde(default, deserialize_with = "deserialize_optional_i64")]
    pub date_expiry: Option<i64>,
    /// Profit as a percentage of stake, when reported.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub profit_percentage: Option<f64>,
    /// Limit orders attached to the contract (take profit / stop loss), when
    /// the venue reports them. Multipliers may not have them set.
    #[serde(default)]
    pub limit_order: Option<LimitOrder>,
}

impl OpenContract {
    /// Best-effort Deriv instrument code (`R_75`) for this open contract.
    #[must_use]
    pub fn resolved_symbol_code(&self) -> Option<String> {
        contract_code_from_parts(
            self.symbol.as_deref(),
            self.longcode.as_deref(),
            self.display_name.as_deref(),
        )
    }

    /// Best-effort namespaced platform symbol (`DERIV:Volatility 75`).
    #[must_use]
    pub fn resolved_namespaced_symbol(&self) -> Option<String> {
        self.resolved_symbol_code()
            .and_then(|code| crate::deriv::namespaced_symbol_for(&code))
    }

    /// Contract direction: `buy` for MULTUP/CALL, `sell` for MULTDOWN/PUT.
    #[must_use]
    pub fn direction(&self) -> Option<&'static str> {
        contract_direction(self.contract_type.as_deref())
    }
}

/// Map a Deriv contract type to the platform's order side label.
#[must_use]
pub fn contract_direction(contract_type: Option<&str>) -> Option<&'static str> {
    let upper = contract_type?.trim().to_ascii_uppercase();
    if upper.starts_with("MULTUP") || upper.starts_with("CALL") || upper == "UP" {
        Some("buy")
    } else if upper.starts_with("MULTDOWN") || upper.starts_with("PUT") || upper == "DOWN" {
        Some("sell")
    } else {
        None
    }
}

/// Limit orders attached to an open contract.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
pub struct LimitOrder {
    /// Take-profit trigger/value reported by the venue (shape varies).
    #[serde(default)]
    pub take_profit: Option<LimitOrderLevel>,
    /// Stop-loss trigger/value reported by the venue (shape varies).
    #[serde(default)]
    pub stop_loss: Option<LimitOrderLevel>,
}

/// One limit-order level. Deriv replies may include `order_amount` and/or
/// display/value fields; we keep the useful numbers.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
pub struct LimitOrderLevel {
    /// The order amount/value when reported.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub order_amount: Option<f64>,
    /// Some replies expose `value` / trigger price.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub value: Option<f64>,
    /// Display name/value.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Order id/reference when present.
    #[serde(default)]
    pub order_date: Option<i64>,
}

/// One closed contract from Deriv's `profit_table` history.
///
/// Every monetary/timing field is optional because Deriv's table shape varies
/// across account types and API revisions; identity (`contract_id`) is required.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ClosedContract {
    /// The venue's contract id.
    #[serde(deserialize_with = "deserialize_u64_flexible")]
    pub contract_id: u64,
    /// Stake paid to open the contract.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub buy_price: Option<f64>,
    /// Value returned when the contract closed.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub sell_price: Option<f64>,
    /// Realized profit/loss in account currency.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub profit: Option<f64>,
    /// Payout reported by the venue, when present.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub payout: Option<f64>,
    /// Profit as a percentage of stake, when reported.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub profit_percentage: Option<f64>,
    /// Purchase time, unix seconds.
    #[serde(default, deserialize_with = "deserialize_optional_i64")]
    pub purchase_time: Option<i64>,
    /// Close/sale time, unix seconds (`sale_time` in some replies).
    #[serde(default, alias = "sale_time", deserialize_with = "deserialize_optional_i64")]
    pub sell_time: Option<i64>,
    /// `MULTUP`, `MULTDOWN`, or another venue contract type.
    #[serde(default)]
    pub contract_type: Option<String>,
    /// Venue symbol code when reported explicitly.
    #[serde(default)]
    pub symbol: Option<String>,
    /// Compact venue contract code (often embeds the instrument code).
    #[serde(default)]
    pub shortcode: Option<String>,
    /// Human-readable contract description.
    #[serde(default)]
    pub longcode: Option<String>,
    /// Account currency.
    #[serde(default)]
    pub currency: Option<String>,
    /// Underlying spot at entry, when the venue includes it in the table.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub entry_spot: Option<f64>,
    /// Underlying spot at exit, when the venue includes it in the table.
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub exit_spot: Option<f64>,
    /// Transaction action (`buy` / `sell`) when the venue reports one row per side.
    #[serde(default)]
    pub action: Option<String>,
    /// Cash amount moved by this row (debit on buy, credit on sell).
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    pub amount: Option<f64>,
    /// Transaction time (unix seconds) on statement-style rows.
    #[serde(default, deserialize_with = "deserialize_optional_i64")]
    pub date: Option<i64>,
}

impl ClosedContract {
    /// Best-effort Deriv instrument code (`R_75`) for this closed contract.
    #[must_use]
    pub fn resolved_symbol_code(&self) -> Option<String> {
        contract_code_from_parts(
            self.symbol.as_deref(),
            self.shortcode.as_deref(),
            self.longcode.as_deref(),
        )
    }

    /// Best-effort namespaced platform symbol (`DERIV:Volatility 75`).
    #[must_use]
    pub fn resolved_namespaced_symbol(&self) -> Option<String> {
        self.resolved_symbol_code()
            .and_then(|code| crate::deriv::namespaced_symbol_for(&code))
    }
}

/// Resolve a Deriv instrument code from a contract's symbol/shortcode/longcode.
fn contract_code_from_parts(
    symbol: Option<&str>,
    shortcode: Option<&str>,
    longcode: Option<&str>,
) -> Option<String> {
    for raw in [symbol, shortcode, longcode].into_iter().flatten() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(instrument) = crate::deriv::DERIV_INSTRUMENTS
            .iter()
            .find(|i| i.code.eq_ignore_ascii_case(trimmed))
        {
            return Some(instrument.code.to_string());
        }
        if let Some(code) = crate::deriv::code_for(trimmed) {
            return Some(code.to_string());
        }
    }
    // Fall back to the longest known code/display-name substring found in the
    // venue text. Longest wins so "Volatility 75 (1s)" is not matched as
    // "Volatility 75".
    let mut best: Option<(usize, &'static str)> = None;
    for raw in [symbol, shortcode, longcode].into_iter().flatten() {
        let haystack = raw.to_ascii_lowercase();
        for instrument in crate::deriv::DERIV_INSTRUMENTS {
            for needle in [instrument.code, instrument.symbol] {
                let needle_l = needle.to_ascii_lowercase();
                if haystack.contains(&needle_l)
                    && best.is_none_or(|(best_len, _)| needle_l.len() > best_len)
                {
                    best = Some((needle_l.len(), instrument.code));
                }
            }
        }
    }
    best.map(|(_, code)| code.to_string())
}

/// Accept an optional contract id encoded as a JSON number or decimal string.
fn deserialize_u64_flexible<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumberOrString {
        Number(u64),
        String(String),
    }
    match NumberOrString::deserialize(deserializer)? {
        NumberOrString::Number(n) => Ok(n),
        NumberOrString::String(s) => s
            .trim()
            .parse::<u64>()
            .map_err(|e| serde::de::Error::custom(format!("invalid Deriv contract id `{s}`: {e}"))),
    }
}

/// Accept an optional number encoded as a JSON number, boolean, or string.
fn deserialize_optional_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumberOrString {
        Number(f64),
        Bool(bool),
        String(String),
    }
    let value = Option::<NumberOrString>::deserialize(deserializer)?;
    match value {
        None => Ok(None),
        Some(NumberOrString::Number(n)) => Ok(Some(n)),
        Some(NumberOrString::Bool(b)) => Ok(Some(if b { 1.0 } else { 0.0 })),
        Some(NumberOrString::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed.parse::<f64>().map(Some).map_err(|e| {
                    serde::de::Error::custom(format!("invalid Deriv number `{s}`: {e}"))
                })
            }
        }
    }
}

/// Accept an optional unix-second timestamp encoded as number or string.
fn deserialize_optional_i64<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumberOrString {
        Number(i64),
        Float(f64),
        String(String),
    }
    let value = Option::<NumberOrString>::deserialize(deserializer)?;
    match value {
        None => Ok(None),
        Some(NumberOrString::Number(n)) => Ok(Some(n)),
        Some(NumberOrString::Float(n)) => Ok(Some(n as i64)),
        Some(NumberOrString::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else if let Ok(n) = trimmed.parse::<i64>() {
                Ok(Some(n))
            } else {
                trimmed.parse::<f64>().map(|n| Some(n as i64)).map_err(|e| {
                    serde::de::Error::custom(format!("invalid Deriv timestamp `{s}`: {e}"))
                })
            }
        }
    }
}

/// The wire envelopes (responses correlate by `req_id`).
#[derive(Debug, Deserialize)]
struct TradeResponse {
    req_id: Option<u64>,
    proposal: Option<serde_json::Value>,
    buy: Option<serde_json::Value>,
    balance: Option<serde_json::Value>,
    portfolio: Option<serde_json::Value>,
    proposal_open_contract: Option<serde_json::Value>,
    profit_table: Option<serde_json::Value>,
    sell: Option<serde_json::Value>,
    error: Option<TradeError>,
}

/// Deriv's error shape.
#[derive(Debug, Deserialize)]
struct TradeError {
    code: Option<String>,
    message: Option<String>,
}

/// Parse the OTP REST reply, surfacing Deriv's `errors` array as a refusal.
pub(crate) fn parse_otp_response(
    http_ok: bool,
    status_code: u16,
    body: &str,
) -> Result<String, MarketDataError> {
    let reply: OtpReply = serde_json::from_str(body)
        .map_err(|e| MarketDataError::Normalization(format!("deriv otp reply: {e}")))?;
    if !http_ok || reply.errors.as_ref().is_some_and(|e| !e.is_empty()) {
        let detail = reply
            .errors
            .as_ref()
            .and_then(|errs| errs.first())
            .map(|err| {
                format!(
                    "{} {}: {}",
                    err.status.unwrap_or(status_code),
                    err.code.as_deref().unwrap_or("error"),
                    err.message.as_deref().unwrap_or("unknown")
                )
            })
            .or_else(|| {
                reply.error.as_ref().map(|err| {
                    format!(
                        "{}: {}",
                        err.code.as_deref().unwrap_or("error"),
                        err.message.as_deref().unwrap_or("unknown")
                    )
                })
            })
            .unwrap_or_else(|| format!("HTTP {status_code}"));
        return Err(MarketDataError::Normalization(format!("deriv {detail}")));
    }
    reply
        .data
        .map(|d| d.url)
        .ok_or_else(|| MarketDataError::Normalization("deriv otp returned no url".to_string()))
}

/// The OTP-authenticated trading session. One short-lived struct per
/// connection; sessions are cheap to rebuild (the OTP is single-use).
#[derive(Debug, Clone)]
pub struct DerivTradingGateway {
    app_id: String,
    rest_url: String,
}

/// The OTP REST reply.
///
/// Deriv's Options REST endpoints return errors in an `errors` array (with
/// HTTP status); some legacy replies use a single `error` object. Both are
/// accepted so a refusal is surfaced verbatim.
#[derive(Debug, Deserialize)]
struct OtpReply {
    data: Option<OtpData>,
    #[serde(default)]
    errors: Option<Vec<RestError>>,
    #[serde(default)]
    error: Option<TradeError>,
}

/// One entry of the REST `errors` array.
#[derive(Debug, Deserialize)]
struct RestError {
    #[serde(default)]
    status: Option<u16>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// The `data` half of the OTP reply.
#[derive(Debug, Deserialize)]
struct OtpData {
    url: String,
}

/// What a verified OTP session proved about the authenticated account.
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedAccount {
    /// The Deriv account id the venue authenticated (from `balance.loginid`).
    pub account_id: String,
    /// `demo` or `real`, read from the OTP-issued WebSocket URL.
    pub environment: String,
    /// Current balance on that account.
    pub balance: f64,
    /// Currency reported with the balance.
    pub currency: Option<String>,
}

/// Which environment an OTP-issued WebSocket URL points at.
///
/// The URL is issued by Deriv; the platform uses it unchanged, and only reads
/// the path to assert it matches the environment the user selected. The URL
/// itself (which contains the single-use OTP) is never logged or returned.
#[must_use]
pub fn environment_from_ws_url(url: &str) -> Option<&'static str> {
    let path = url.split('?').next().unwrap_or(url).trim_end_matches('/');
    if path.ends_with("/options/ws/demo") {
        Some("demo")
    } else if path.ends_with("/options/ws/real") {
        Some("real")
    } else {
        None
    }
}

/// Replace any `otp=...` query value in a string with `otp=[redacted]`.
///
/// Used on error text so a websocket URL carrying a single-use OTP can never
/// reach a log line, API error body, or frontend response.
#[must_use]
pub fn redact_otp(text: &str) -> String {
    let Some(start) = text.find("otp=") else {
        return text.to_string();
    };
    let rest = &text[start + 4..];
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ')' | ']' | '}' | ',' | ';' | ':'))
        .unwrap_or(rest.len());
    format!("{}otp=[redacted]{}", &text[..start], &rest[end..])
}

/// Verify that a `balance` reply belongs to the selected account and that the
/// OTP session's environment matches what the platform expects.
pub fn validate_balance_reply(
    selected_account_id: &str,
    expected_environment: Option<&str>,
    ws_environment: &str,
    loginid: Option<&str>,
    currency: Option<&str>,
    expected_currency: Option<&str>,
) -> Result<(), MarketDataError> {
    if let Some(expected) = expected_environment {
        if ws_environment != expected {
            return Err(MarketDataError::Normalization(format!(
                "deriv environment mismatch: selected {expected}, venue opened {ws_environment}"
            )));
        }
    }
    if expected_environment == Some("demo") && ws_environment != "demo" {
        return Err(MarketDataError::Normalization(
            "deriv refused: demo mode would have connected to a non-demo websocket".to_string(),
        ));
    }
    let loginid = loginid.ok_or_else(|| {
        MarketDataError::Normalization(
            "deriv balance reply did not identify the authenticated account".to_string(),
        )
    })?;
    if loginid != selected_account_id {
        return Err(MarketDataError::Normalization(format!(
            "deriv authenticated account mismatch: selected {selected_account_id}, venue authenticated {loginid}"
        )));
    }
    if let Some(expected) = expected_currency {
        if let Some(actual) = currency {
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(MarketDataError::Normalization(format!(
                    "deriv account currency mismatch: selected {expected}, venue reported {actual}"
                )));
            }
        }
    }
    Ok(())
}

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

impl DerivTradingGateway {
    /// From the environment: `DERIV_APP_ID` (required here -- attribution is
    /// the whole point of this gateway; the data fallback id does NOT tag
    /// your commission).
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            app_id: std::env::var("DERIV_APP_ID")
                .unwrap_or_else(|_| crate::deriv::DEFAULT_APP_ID.to_string()),
            rest_url: DERIV_REST_URL.to_string(),
        }
    }

    /// With an explicit endpoint (tests).
    #[must_use]
    pub fn new(app_id: impl Into<String>, rest_url: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            rest_url: rest_url.into(),
        }
    }

    /// The OTP call: `POST /trading/v1/options/accounts/{accountId}/otp`
    /// with `Authorization: Bearer <token>` and `Deriv-App-ID`. The PAT is a
    /// user secret and only ever rides the Authorization header.
    ///
    /// # Errors
    /// [`MarketDataError::Normalization`] on a Deriv refusal or a transport
    /// failure.
    pub async fn otp_url(&self, account_id: &str, token: &str) -> Result<String, MarketDataError> {
        let url = format!(
            "{}/trading/v1/options/accounts/{account_id}/otp",
            self.rest_url
        );
        let response = reqwest::Client::new()
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Deriv-App-ID", &self.app_id)
            .send()
            .await
            .map_err(|e| MarketDataError::Normalization(format!("deriv otp failed: {e}")))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| MarketDataError::Normalization(format!("deriv otp reply: {e}")))?;
        parse_otp_response(status.is_success(), status.as_u16(), &text)
    }

    /// Connect to an OTP-issued trading URL.
    async fn connect_trading(&self, url: &str) -> Result<WsStream, MarketDataError> {
        let (socket, _) = tokio_tungstenite::connect_async(url).await.map_err(|e| {
            // A connect error can echo the URL, and the URL carries the
            // single-use OTP. Redact it before the error leaves this layer.
            let text = redact_otp(&e.to_string());
            MarketDataError::Normalization(format!("deriv trading connect: {text}"))
        })?;
        Ok(socket)
    }

    /// One request/response round trip on an existing trading socket,
    /// correlated by `req_id` (other envelopes -- stream pushes, heartbeats --
    /// are skipped while waiting).
    async fn call(
        &self,
        socket: &mut WsStream,
        body: serde_json::Value,
    ) -> Result<TradeResponse, MarketDataError> {
        socket
            .send(Message::Text(body.to_string().into()))
            .await
            .map_err(|e| MarketDataError::Normalization(format!("deriv trading send: {e}")))?;
        let want = body.get("req_id").and_then(|v| v.as_u64());
        loop {
            let Some(frame) = socket.next().await else {
                return Err(MarketDataError::Normalization(
                    "deriv trading closed the socket".to_string(),
                ));
            };
            let frame = frame.map_err(|e| {
                MarketDataError::Normalization(format!("deriv trading socket: {e}"))
            })?;
            let Message::Text(text) = frame else { continue };
            let parsed: TradeResponse = serde_json::from_str(&text)
                .map_err(|e| MarketDataError::Normalization(format!("deriv trading reply: {e}")))?;
            if let Some(err) = &parsed.error {
                return Err(MarketDataError::from(err));
            }
            if want.is_some() && parsed.req_id == want {
                return Ok(parsed);
            }
            if want.is_none() && parsed.req_id.is_none() {
                return Ok(parsed);
            }
        }
    }

    /// Full session in one call: connect via OTP and run `f` over it. The
    /// OTP is single-use, so every session is a fresh socket.
    ///
    /// The session proves it belongs to `account_id` (the `balance` reply's
    /// `loginid`) before `f` runs. `expected_environment` is `Some("demo")` or
    /// `Some("real")` when the caller has already selected an environment; the
    /// OTP-issued websocket URL must match it.
    pub async fn session_checked<T>(
        &self,
        account_id: &str,
        token: &str,
        expected_environment: Option<&str>,
        expected_currency: Option<&str>,
        f: impl FnOnce(TradingSession) -> futures::future::BoxFuture<'_, Result<T, MarketDataError>>,
    ) -> Result<(VerifiedAccount, T), MarketDataError> {
        let url = self.otp_url(account_id, token).await?;
        let ws_environment = environment_from_ws_url(&url).ok_or_else(|| {
            MarketDataError::Normalization(
                "deriv otp returned an unrecognized websocket endpoint".to_string(),
            )
        })?;
        if let Some(expected) = expected_environment {
            if ws_environment != expected {
                return Err(MarketDataError::Normalization(format!(
                    "deriv environment mismatch: selected {expected}, venue issued {ws_environment} websocket"
                )));
            }
        }
        let socket = self.connect_trading(&url).await?;
        let mut session = TradingSession {
            socket,
            gateway: self,
            next_req: 1,
        };
        let balance = session.balance_info().await?;
        validate_balance_reply(
            account_id,
            expected_environment,
            ws_environment,
            balance.loginid.as_deref(),
            balance.currency.as_deref(),
            expected_currency,
        )?;
        let verified = VerifiedAccount {
            account_id: balance.loginid.clone().unwrap_or_else(|| account_id.to_string()),
            environment: ws_environment.to_string(),
            balance: balance.balance,
            currency: balance.currency,
        };
        let result = f(session).await?;
        Ok((verified, result))
    }

    /// Connect via OTP, verify the authenticated account/environment/balance,
    /// and close the session. Used by the account-connect flow before trading
    /// is enabled.
    pub async fn verify_account(
        &self,
        account_id: &str,
        token: &str,
        expected_environment: &str,
        expected_currency: Option<&str>,
    ) -> Result<VerifiedAccount, MarketDataError> {
        self.session_checked(
            account_id,
            token,
            Some(expected_environment),
            expected_currency,
            |_session| Box::pin(async { Ok(()) }),
        )
        .await
        .map(|(verified, ())| verified)
    }
}

impl From<&TradeError> for MarketDataError {
    fn from(err: &TradeError) -> Self {
        MarketDataError::Normalization(format!(
            "deriv {}: {}",
            err.code.clone().unwrap_or_else(|| "error".to_string()),
            err.message.clone().unwrap_or_else(|| "unknown".to_string())
        ))
    }
}

/// The `balance` reply fields the platform verifies against the selection.
#[derive(Debug, Clone, PartialEq)]
pub struct BalanceInfo {
    /// Account balance in account currency.
    pub balance: f64,
    /// Account currency, when reported.
    pub currency: Option<String>,
    /// Authenticated login id, when reported.
    pub loginid: Option<String>,
}

/// An open trading session: one socket, incrementing `req_id`s.
pub struct TradingSession<'a> {
    socket: WsStream,
    gateway: &'a DerivTradingGateway,
    next_req: u64,
}

impl<'a> TradingSession<'a> {
    fn req_id(&mut self) -> u64 {
        let id = self.next_req;
        self.next_req += 1;
        id
    }

    /// The account balance and the identity it belongs to.
    ///
    /// # Errors
    /// As [`DerivTradingGateway::otp_url`].
    pub async fn balance_info(&mut self) -> Result<BalanceInfo, MarketDataError> {
        let id = self.req_id();
        let body = serde_json::json!({ "balance": 1, "req_id": id });
        let reply = self.gateway.call(&mut self.socket, body).await?;
        let b = reply.balance.ok_or_else(|| {
            MarketDataError::Normalization("deriv balance reply missing".to_string())
        })?;
        let balance = b.get("balance").and_then(|v| v.as_f64()).ok_or_else(|| {
            MarketDataError::Normalization("deriv balance reply had no balance".to_string())
        })?;
        Ok(BalanceInfo {
            balance,
            currency: b.get("currency").and_then(|v| v.as_str()).map(str::to_string),
            loginid: b.get("loginid").and_then(|v| v.as_str()).map(str::to_string),
        })
    }

    /// The account balance.
    ///
    /// # Errors
    /// As [`DerivTradingGateway::otp_url`].
    pub async fn balance(&mut self) -> Result<f64, MarketDataError> {
        Ok(self.balance_info().await?.balance)
    }

    /// Quote a contract (`proposal`): the id `buy` consumes and the ask price.
    ///
    /// # Errors
    /// As [`DerivTradingGateway::otp_url`].
    pub async fn proposal(&mut self, params: &ProposalParams) -> Result<Proposal, MarketDataError> {
        let id = self.req_id();
        let body = params.to_request(id);
        let reply = self.gateway.call(&mut self.socket, body).await?;
        let p = reply.proposal.ok_or_else(|| {
            MarketDataError::Normalization("deriv proposal reply missing".to_string())
        })?;
        let proposal: Proposal = serde_json::from_value(p)
            .map_err(|e| MarketDataError::Normalization(format!("deriv proposal shape: {e}")))?;
        Ok(proposal)
    }

    /// Buy with a proposal id at a max price.
    ///
    /// # Errors
    /// As [`DerivTradingGateway::otp_url`].
    pub async fn buy(
        &mut self,
        proposal_id: &str,
        max_price: f64,
    ) -> Result<Purchase, MarketDataError> {
        let id = self.req_id();
        let body = serde_json::json!({
            "buy": proposal_id,
            "price": max_price,
            "req_id": id,
        });
        let reply = self.gateway.call(&mut self.socket, body).await?;
        let b = reply
            .buy
            .ok_or_else(|| MarketDataError::Normalization("deriv buy reply missing".to_string()))?;
        let purchase: Purchase = serde_json::from_value(b)
            .map_err(|e| MarketDataError::Normalization(format!("deriv buy shape: {e}")))?;
        Ok(purchase)
    }

    /// The portfolio of open contracts.
    ///
    /// # Errors
    /// As [`DerivTradingGateway::otp_url`].
    pub async fn portfolio(&mut self) -> Result<Vec<OpenContract>, MarketDataError> {
        let id = self.req_id();
        let body = serde_json::json!({ "portfolio": 1, "req_id": id });
        let reply = self.gateway.call(&mut self.socket, body).await?;
        let p = reply.portfolio.ok_or_else(|| {
            MarketDataError::Normalization("deriv portfolio reply missing".to_string())
        })?;
        let contracts = p
            .get("contracts")
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::new();
        for c in contracts {
            out.push(serde_json::from_value(c).map_err(|e| {
                MarketDataError::Normalization(format!("deriv contract shape: {e}"))
            })?);
        }
        Ok(out)
    }

    /// Closed contract history from Deriv's `profit_table`.
    ///
    /// # Errors
    /// As [`DerivTradingGateway::otp_url`].
    pub async fn profit_table(&mut self, limit: u32) -> Result<Vec<ClosedContract>, MarketDataError> {
        let id = self.req_id();
        let body = serde_json::json!({
            "profit_table": 1,
            "description": 1,
            "limit": limit.clamp(1, 1000),
            "sort": "DESC",
            "req_id": id,
        });
        let reply = self.gateway.call(&mut self.socket, body).await?;
        let p = reply.profit_table.ok_or_else(|| {
            MarketDataError::Normalization("deriv profit_table reply missing".to_string())
        })?;
        let transactions = p
            .get("transactions")
            .and_then(|t| t.as_array())
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::with_capacity(transactions.len());
        for tx in transactions {
            // Statement/profit-table replies include non-contract cash rows
            // (deposits, withdrawals, adjustments) that have no contract id.
            let has_contract = tx
                .get("contract_id")
                .is_some_and(|v| !v.is_null() && v.as_str() != Some(""));
            if !has_contract {
                continue;
            }
            match serde_json::from_value::<ClosedContract>(tx) {
                Ok(contract) => out.push(contract),
                Err(e) => {
                    return Err(MarketDataError::Normalization(format!(
                        "deriv closed contract shape: {e}"
                    )));
                }
            }
        }
        Ok(out)
    }

    /// Sell a contract early at (at most) `price`.
    ///
    /// # Errors
    /// As [`DerivTradingGateway::otp_url`].
    pub async fn sell(&mut self, contract_id: u64, price: f64) -> Result<f64, MarketDataError> {
        let id = self.req_id();
        let body = serde_json::json!({
            "sell": contract_id,
            "price": price,
            "req_id": id,
        });
        let reply = self.gateway.call(&mut self.socket, body).await?;
        let s = reply.sell.ok_or_else(|| {
            MarketDataError::Normalization("deriv sell reply missing".to_string())
        })?;
        s.get("sold_for").and_then(|v| v.as_f64()).ok_or_else(|| {
            MarketDataError::Normalization("deriv sell reply had no price".to_string())
        })
    }
}

/// One contract's lifecycle as a small explicit state machine: quoted →
/// purchased → open → closed (sold, expired, or stopped out). Every order
/// the platform places becomes one of these, so "what stage is this contract
/// at" is a value with transitions, not a pile of ad-hoc flags.
#[derive(Debug, Clone, PartialEq)]
pub enum ContractOrder {
    /// A proposal exists but nothing was bought.
    Quoted(Proposal),
    /// Bought and open: the venue's contract id plus what we paid.
    Open {
        /// The venue's contract id.
        contract_id: u64,
        /// The proposal the purchase consumed.
        proposal: Proposal,
        /// The purchase price paid.
        purchase_price: f64,
    },
    /// Terminal: closed by sell, expiry, or stop-out, with the final PnL.
    Closed {
        /// The venue's contract id.
        contract_id: u64,
        /// How it ended.
        reason: CloseReason,
        /// Final realized PnL in account currency.
        pnl: f64,
    },
}

/// Why a contract closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// Sold early via `sell`.
    SoldEarly,
    /// Expired by clock (expiry contracts).
    Expired,
    /// The stake was consumed (stop-out).
    StoppedOut,
    /// A limit-order take-profit fired.
    TakeProfit,
    /// A limit-order stop-loss fired.
    StopLoss,
}

impl ContractOrder {
    /// Buy a quote: Quoted → Open (or straight to Closed on a rejected price).
    #[must_use]
    pub fn buy(self, purchase: &Purchase) -> Self {
        match self {
            ContractOrder::Quoted(proposal) => ContractOrder::Open {
                contract_id: purchase.contract_id,
                proposal,
                purchase_price: purchase.purchase_price.unwrap_or_default(),
            },
            // Re-buying is a caller bug; keep the terminal/open state as-is.
            other => other,
        }
    }

    /// Close an open contract with a reason and its PnL: Open → Closed.
    #[must_use]
    pub fn close(self, reason: CloseReason, pnl: f64) -> Self {
        match self {
            ContractOrder::Open { contract_id, .. } => ContractOrder::Closed {
                contract_id,
                reason,
                pnl,
            },
            other => other,
        }
    }

    /// Whether the contract is in its terminal state.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(self, ContractOrder::Closed { .. })
    }
}

// The multiplier PnL model lives in analytics-core so the trading adapter and
// the strategy simulator share one implementation. Re-exported here so the
// adapter's imports keep working.
pub use analytics_core::multiplier::{multiplier_pnl, path_outcome, stop_out_level, PathOutcome};

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_http_once(
        status_line: &'static str,
        body: &'static str,
    ) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().expect("addr");
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = Vec::new();
            let mut chunk = [0u8; 512];
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            String::from_utf8_lossy(&buf).to_string()
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn otp_query_is_redacted_from_error_text() {
        assert_eq!(
            redact_otp("connect failed for wss://api.derivws.com/trading/v1/options/ws/demo?otp=secret123: 401"),
            "connect failed for wss://api.derivws.com/trading/v1/options/ws/demo?otp=[redacted]: 401"
        );
        assert_eq!(redact_otp("no secret here"), "no secret here");
    }

    #[test]
    fn otp_ws_url_environment_is_read_from_the_issued_url_only() {
        assert_eq!(
            environment_from_ws_url("wss://api.derivws.com/trading/v1/options/ws/demo?otp=abc"),
            Some("demo")
        );
        assert_eq!(
            environment_from_ws_url("wss://api.derivws.com/trading/v1/options/ws/real?otp=abc"),
            Some("real")
        );
        assert_eq!(
            environment_from_ws_url("wss://example.com/other/path?otp=abc"),
            None
        );
    }

    #[test]
    fn balance_verification_rejects_wrong_account_environment_or_currency() {
        // Correct demo selection + matching loginid + currency.
        validate_balance_reply(
            "VRTC90001",
            Some("demo"),
            "demo",
            Some("VRTC90001"),
            Some("USD"),
            Some("USD"),
        )
        .expect("valid");

        // Real account cannot be authenticated while demo is selected.
        let err = validate_balance_reply(
            "VRTC90001",
            Some("demo"),
            "real",
            Some("VRTC90001"),
            Some("USD"),
            Some("USD"),
        )
        .expect_err("env mismatch");
        assert!(err.to_string().contains("environment mismatch"), "{err}");

        // A different account than the selected one is refused even in the
        // right environment.
        let err = validate_balance_reply(
            "VRTC90001",
            Some("demo"),
            "demo",
            Some("VRTC90002"),
            Some("USD"),
            Some("USD"),
        )
        .expect_err("account mismatch");
        assert!(err.to_string().contains("account mismatch"), "{err}");

        // Missing loginid cannot prove which account is authenticated.
        let err = validate_balance_reply(
            "VRTC90001",
            Some("demo"),
            "demo",
            None,
            Some("USD"),
            Some("USD"),
        )
        .expect_err("missing loginid");
        assert!(err.to_string().contains("did not identify"), "{err}");

        let err = validate_balance_reply(
            "VRTC90001",
            Some("demo"),
            "demo",
            Some("VRTC90001"),
            Some("EUR"),
            Some("USD"),
        )
        .expect_err("currency mismatch");
        assert!(err.to_string().contains("currency mismatch"), "{err}");
    }

    #[test]
    fn otp_rest_errors_and_success_parse() {
        let url = parse_otp_response(
            true,
            200,
            r#"{"data":{"url":"wss://api.derivws.com/trading/v1/options/ws/demo?otp=abc123"}}"#,
        )
        .expect("otp url");
        assert_eq!(
            url,
            "wss://api.derivws.com/trading/v1/options/ws/demo?otp=abc123"
        );

        let err = parse_otp_response(
            false,
            401,
            r#"{"errors":[{"status":401,"code":"Unauthorized","message":"Invalid or missing authentication credentials"}]}"#,
        )
        .expect_err("errors array");
        assert!(err.to_string().contains("Unauthorized"), "{err}");
    }

    #[tokio::test]
    async fn otp_call_sends_pat_and_app_id_headers_and_returns_url_unchanged() {
        let (base, handle) = mock_http_once(
            "200 OK",
            r#"{"data":{"url":"wss://api.derivws.com/trading/v1/options/ws/demo?otp=one-time"}}"#,
        );
        let gateway = DerivTradingGateway::new("APP123", base);
        let url = gateway
            .otp_url("VRTC90001", "pat-secret")
            .await
            .expect("otp");
        assert_eq!(
            url,
            "wss://api.derivws.com/trading/v1/options/ws/demo?otp=one-time"
        );
        let request = handle.join().expect("mock server");
        assert!(request.contains("POST /trading/v1/options/accounts/VRTC90001/otp"));
        assert!(request.contains("authorization: Bearer pat-secret")
            || request.to_lowercase().contains("authorization: bearer pat-secret"));
        assert!(request.to_lowercase().contains("deriv-app-id: app123"));
    }

    #[tokio::test]
    async fn otp_call_surfaces_rest_error_array() {
        let (base, handle) = mock_http_once(
            "400 Bad Request",
            r#"{"errors":[{"status":400,"code":"ValidationError","message":"Invalid account ID"}]}"#,
        );
        let gateway = DerivTradingGateway::new("APP123", base);
        let err = gateway
            .otp_url("BAD", "pat-secret")
            .await
            .expect_err("refused");
        assert!(err.to_string().contains("Invalid account ID"), "{err}");
        let _ = handle.join();
    }

    #[tokio::test]
    async fn expired_otp_is_surfaced_and_reconnect_requests_a_fresh_otp() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = std::thread::spawn(move || {
            let responses = [
                (
                    "401 Unauthorized",
                    r#"{"errors":[{"status":401,"code":"ExpiredOTP","message":"OTP has expired"}]}"#,
                ),
                (
                    "200 OK",
                    r#"{"data":{"url":"wss://api.derivws.com/trading/v1/options/ws/demo?otp=fresh"}}"#,
                ),
            ];
            let mut requests = Vec::new();
            for (status_line, body) in responses {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = Vec::new();
                let mut chunk = [0u8; 512];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                requests.push(String::from_utf8_lossy(&buf).to_string());
                let response = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
            requests
        });
        let gateway = DerivTradingGateway::new("APP123", format!("http://{addr}"));
        let err = gateway
            .otp_url("VRTC90001", "pat-secret")
            .await
            .expect_err("expired OTP");
        assert!(err.to_string().contains("ExpiredOTP"), "{err}");
        // A second request uses the same selected account id and gets a new
        // single-use OTP URL; the old one is never reused.
        let url = gateway
            .otp_url("VRTC90001", "pat-secret")
            .await
            .expect("fresh OTP");
        assert_eq!(
            url,
            "wss://api.derivws.com/trading/v1/options/ws/demo?otp=fresh"
        );
        let requests = handle.join().expect("mock server");
        assert_eq!(requests.len(), 2);
        for request in &requests {
            assert!(request.contains("POST /trading/v1/options/accounts/VRTC90001/otp"));
        }
    }

    #[tokio::test]
    async fn session_refuses_an_otp_websocket_in_the_wrong_environment() {
        // The token opens both accounts, but demo was selected. If the venue
        // issues a real websocket URL, the platform refuses before connecting.
        let (base, handle) = mock_http_once(
            "200 OK",
            r#"{"data":{"url":"wss://api.derivws.com/trading/v1/options/ws/real?otp=real"}}"#,
        );
        let gateway = DerivTradingGateway::new("APP123", base);
        let err = gateway
            .verify_account("VRTC90001", "pat-secret", "demo", Some("USD"))
            .await
            .expect_err("must refuse real WS in demo mode");
        let msg = err.to_string();
        assert!(msg.contains("environment mismatch"), "{msg}");
        assert!(!msg.contains("otp="), "the issued URL/OTP must not leak: {msg}");
        let _ = handle.join();
    }

    #[tokio::test]
    #[ignore = "live trading round-trip: needs DERIV_TEST_TOKEN (trade-scoped PAT) and DERIV_TEST_ACCOUNT (a VRTC demo loginid) in the environment"]
    async fn demo_multiplier_round_trip() {
        let Ok(token) = std::env::var("DERIV_TEST_TOKEN") else {
            eprintln!("DERIV_TEST_TOKEN unset; skipping the live round-trip");
            return;
        };
        let Ok(account) = std::env::var("DERIV_TEST_ACCOUNT") else {
            eprintln!("DERIV_TEST_ACCOUNT unset; skipping the live round-trip");
            return;
        };
        let gateway = DerivTradingGateway::from_env();
        gateway
            .session_checked(&account, &token, Some("demo"), None, |mut s| {
                Box::pin(async move {
                    let balance = s.balance().await?;
                    assert!(balance > 1.0, "the demo account is funded: {balance}");
                    let proposal = s
                        .proposal(&ProposalParams::multiplier_up("R_75", 1.0, 100.0, "USD"))
                        .await?;
                    assert!(proposal.ask_price > 0.0 && proposal.ask_price <= 1.05);
                    let purchase = s.buy(&proposal.id, proposal.ask_price * 1.05).await?;
                    let open = s.portfolio().await?;
                    assert!(
                        open.iter().any(|c| c.contract_id == purchase.contract_id),
                        "the portfolio holds the contract"
                    );
                    let sold = s.sell(purchase.contract_id, 0.0).await?;
                    assert!(sold >= 0.0, "sold for {sold}");
                    Ok(())
                })
            })
            .await
            .expect("the demo round-trip completes");
    }

    #[test]
    fn portfolio_contract_keeps_entry_and_identity_fields() {
        let contract: OpenContract = serde_json::from_value(serde_json::json!({
            "contract_id": 123456789,
            "symbol": "R_75",
            "contract_type": "MULTUP",
            "buy_price": "10.00",
            "profit": "-0.42",
            "entry_spot": 4321.5,
            "entry_tick": "4321.4",
            "current_spot": "4330.25",
            "multiplier": 100,
            "purchase_time": "1700000000",
            "date_start": 1700000001,
            "currency": "USD",
            "is_sold": 0,
            "is_valid_to_sell": "1",
            "longcode": "Multiplier up",
            "display_name": "Vol 75"
        }))
        .expect("portfolio contract parses");
        assert_eq!(contract.contract_id, 123456789);
        assert_eq!(contract.symbol.as_deref(), Some("R_75"));
        assert_eq!(contract.contract_type.as_deref(), Some("MULTUP"));
        assert_eq!(contract.buy_price, Some(10.0));
        assert_eq!(contract.profit, Some(-0.42));
        assert_eq!(contract.entry_spot, Some(4321.5));
        assert_eq!(contract.entry_tick, Some(4321.4));
        assert_eq!(contract.current_spot, Some(4330.25));
        assert_eq!(contract.multiplier, Some(100.0));
        assert_eq!(contract.purchase_time, Some(1_700_000_000));
        assert_eq!(contract.date_start, Some(1_700_000_001));
        assert_eq!(contract.currency.as_deref(), Some("USD"));
        assert_eq!(contract.is_sold, Some(0.0));
        assert_eq!(contract.is_valid_to_sell, Some(1.0));
        assert_eq!(contract.longcode.as_deref(), Some("Multiplier up"));
        assert_eq!(contract.display_name.as_deref(), Some("Vol 75"));
    }

    #[test]
    fn partial_contract_replies_keep_contract_id_and_profit() {
        let contract: OpenContract = serde_json::from_value(serde_json::json!({
            "contract_id": 7,
            "profit": 0.25
        }))
        .expect("partial contract parses");
        assert_eq!(contract.contract_id, 7);
        assert_eq!(contract.profit, Some(0.25));
        assert_eq!(contract.symbol, None);
        assert_eq!(contract.entry_spot, None);
    }

    #[test]
    fn the_contract_lifecycle_moves_forward_only() {
        let proposal = Proposal {
            id: "p1".to_string(),
            ask_price: 1.0,
            payout: None,
        };
        let order = ContractOrder::Quoted(proposal.clone());
        assert!(!order.is_terminal());
        let purchased = order.buy(&Purchase {
            contract_id: 42,
            purchase_price: Some(1.0),
            balance_after: Some(99.0),
        });
        assert!(!purchased.is_terminal());
        let closed = purchased.close(CloseReason::SoldEarly, 0.35);
        assert!(closed.is_terminal());
        assert!(matches!(
            closed,
            ContractOrder::Closed { contract_id: 42, reason: CloseReason::SoldEarly, pnl } if (pnl - 0.35).abs() < 1e-9
        ));
        // Terminal stays terminal under further transitions.
        let still = closed.clone().close(CloseReason::TakeProfit, 9.0);
        assert_eq!(still, closed);
    }

    #[test]
    fn the_proposal_request_carries_the_multiplier_shape() {
        let p = ProposalParams::multiplier_up("R_75", 10.0, 100.0, "USD");
        let req = p.to_request(7);
        assert_eq!(req["proposal"], 1);
        assert_eq!(req["contract_type"], "MULTUP");
        assert_eq!(req["underlying_symbol"], "R_75");
        assert_eq!(req["amount"], 10.0);
        assert_eq!(req["multiplier"], 100.0);
        assert_eq!(req["req_id"], 7);
        assert_eq!(req["basis"], "stake");
        assert!(
            req.get("duration").is_none(),
            "multipliers do not expire by clock"
        );
        let down = ProposalParams::multiplier_down("R_75", 5.0, 50.0, "USD");
        assert_eq!(down.contract_type, "MULTDOWN");
        let mut with_limits = ProposalParams::multiplier_up("R_75", 10.0, 100.0, "USD");
        with_limits.take_profit = Some(105.0);
        with_limits.stop_loss = Some(97.0);
        let req = with_limits.to_request(1);
        assert_eq!(req["limit_order"]["take_profit"], 105.0);
        assert_eq!(req["limit_order"]["stop_loss"], 97.0);
    }

    #[test]
    fn multiplier_pnl_scales_the_move_and_caps_the_loss() {
        // +1% move on a 100x multiplier is +100% of stake.
        let pnl = multiplier_pnl(100.0, 101.0, 10.0, 100.0, true);
        assert!((pnl - 10.0).abs() < 1e-9);
        // The same move against a MULTDOWN: -100% of stake = stop-out.
        let pnl = multiplier_pnl(100.0, 101.0, 10.0, 100.0, false);
        assert_eq!(pnl, -10.0);
        // A -2% move at 100x is -200% of stake, but the loss caps at -stake.
        let pnl = multiplier_pnl(100.0, 98.0, 10.0, 100.0, true);
        assert_eq!(pnl, -10.0);
        // Stop-out levels: 1/multiplier of entry in the adverse direction.
        assert!((stop_out_level(100.0, 100.0, true) - 99.0).abs() < 1e-9);
        assert!((stop_out_level(100.0, 100.0, false) - 101.0).abs() < 1e-9);
        assert!((stop_out_level(100.0, 50.0, true) - 98.0).abs() < 1e-9);
    }

    #[test]
    fn the_path_outcome_honors_stop_out_before_limit_orders() {
        let c = |h: f64, l: f64| Candle {
            symbol: "T".to_string(),
            timeframe: analytics_core::types::Timeframe::M1,
            open_time: 0,
            open: 100.0,
            high: h,
            low: l,
            close: 100.0,
            volume: 0.0,
            buy_volume: 0.0,
            sell_volume: 0.0,
        };
        // Riding: nothing touched.
        assert_eq!(
            path_outcome(&c(101.0, 99.5), 100.0, 100.0, true, Some(105.0), Some(98.5)),
            PathOutcome::Open
        );
        // The stop-out (99.0 for 100x long) fires.
        assert_eq!(
            path_outcome(&c(101.0, 98.9), 100.0, 100.0, true, Some(105.0), Some(98.5)),
            PathOutcome::StoppedOut
        );
        // A user stop-loss ABOVE the stop-out (99.5 > 99.0) fires on its own
        // level -- the low 99.4 touches it without reaching the stop-out.
        assert_eq!(
            path_outcome(&c(101.0, 99.4), 100.0, 100.0, true, Some(105.0), Some(99.5)),
            PathOutcome::StopLoss
        );
        // Take profit for a long at the high.
        assert_eq!(
            path_outcome(&c(105.5, 99.5), 100.0, 100.0, true, Some(105.0), Some(98.5)),
            PathOutcome::TakeProfit
        );
        // SHORT: the stop-out is above (101.0 for 100x).
        assert_eq!(
            path_outcome(&c(101.1, 99.0), 100.0, 100.0, false, None, None),
            PathOutcome::StoppedOut
        );
        // SHORT take-profit at the low.
        assert_eq!(
            path_outcome(&c(100.5, 94.0), 100.0, 100.0, false, Some(95.0), None),
            PathOutcome::TakeProfit
        );
    }
}
