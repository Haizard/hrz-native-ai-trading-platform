//! `/brokers` — a user's own exchange accounts (`docs/15-RISK-COMPLIANCE.md`).
//!
//! ## The shape of the product this route set exists for
//!
//! The platform is where analysis happens; the trading happens on the user's
//! account. So the user picks a broker the platform supports, hands over a key
//! scoped to trading, and from then on a live bot places *their* orders. Before
//! `0007`, "connect a venue" meant the operator set `BINANCE_API_KEY` on the
//! deployment, so every bot on the platform traded one account that belonged to
//! nobody in particular. This is the difference between a demo and a product.
//!
//! ## What happens to a key, and where it cannot go
//!
//! 1. It arrives in a request body and is sealed immediately, in this process,
//!    by [`trading_engine::SecretVault`].
//! 2. The plaintext exists for the length of one request and is then zeroized
//!    on drop. It is never logged, never returned, and never written to the
//!    audit trail -- `docs/15` is explicit that the trail must not contain one,
//!    and the failure it guards against is a `tracing::debug!` somebody adds
//!    while debugging.
//! 3. The ciphertext is bound to `(user_id, venue)`, so a row moved between
//!    users cannot be decrypted at all.
//!
//! The only thing that ever leaves this module about a key is *whether one
//! exists* and *whether it works*, which is what [`BrokerAccountResponse`]
//! carries.
//!
//! ## Verifying is not optional, and it refuses withdrawal keys
//!
//! [`connect`] checks the key against the venue before returning, because a key
//! that is merely stored produces a bot that starts, places nothing, and
//! reports a 401 into a log nobody is reading -- and the user's mental model is
//! that they are trading. `AccountCheck::refusals` is where the policy lives:
//! a key that cannot trade is useless, and a key that *can withdraw* is refused
//! outright. The platform places orders and never moves funds, so withdrawal
//! permission on a key another system holds is pure downside -- and `docs/15`
//! asks for trading-only scoping, which is enforceable here rather than merely
//! advised.
//!
//! ## Disconnect stops the bots that are already running
//!
//! The same reasoning as `venue_routes::revoke`, and the same order: record,
//! then act. A disconnect that only changed what *future* bots may do would
//! leave a live bot trading an account its owner has just withdrawn consent
//! for, with real orders, which is the failure this endpoint exists to prevent.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use trading_engine::{AccountCheck, BinanceRest, SealedCredentials, SecretScope};

use crate::auth::UserContext;
use crate::error::ApiError;
use crate::extract::ApiJson;
use crate::venue_routes::KNOWN_VENUES;
use crate::AppState;

/// The longest label a user may give an account.
///
/// The label is a column and appears in a bot list, so an unbounded one is both
/// an unbounded row and a UI that cannot lay out. 120 is past any real desk
/// name and short enough that a pasted document is refused rather than stored.
const MAX_LABEL: usize = 120;

/// The longest API key or secret accepted.
///
/// Not a validation of the exchange's format -- that is the venue's business and
/// it is checked against the venue. This is a bound on what one authenticated
/// request can make the process hold, which is the version of the problem this
/// server is responsible for.
const MAX_CREDENTIAL: usize = 512;

/// What the platform knows about a venue it can connect.
///
/// A closed list, keyed by the same lowercase names as
/// [`KNOWN_VENUES`], because the venus is compared against what an adapter
/// reports and free text would produce an account that is connected and can
/// never be traded. [`every_known_venue_is_described`] holds the two lists
/// together -- adding a venue to `KNOWN_VENUES` without a description here is
/// an account a user can opt into and cannot find in the picker.
///
/// [`every_known_venue_is_described`]: tests::every_known_venue_is_described
struct BrokerDescription {
    venue: &'static str,
    name: &'static str,
    /// Where the user creates a trading-only key.
    keys_url: &'static str,
    /// What to tell them while they are on that page.
    guidance: &'static str,
}

const SUPPORTED: [BrokerDescription; 3] = [
    BrokerDescription {
        venue: "binance",
        name: "Binance",
        keys_url: "https://www.binance.com/en/my/settings/api-management",
        guidance:
            "Create an API key with **Enable Reading** and **Enable Spot & Margin Trading** only. \
               Leave **Enable Withdrawals** off -- this platform places orders and never moves \
               funds, and a key that can withdraw is refused here.",
    },
    BrokerDescription {
        venue: "binance_testnet",
        name: "Binance Testnet (Demo)",
        keys_url: "https://testnet.binance.vision/",
        guidance:
            "Create an API key on Binance Spot Testnet with **Enable Reading** and                **Enable Spot & Margin Trading** only, and leave withdrawals off. Testnet                funds are not real; this venue has its own gate opt-in and cannot spend                mainnet balances.",
    },
    BrokerDescription {
        venue: "deriv",
        name: "Deriv",
        keys_url: "https://developers.deriv.com/dashboard",
        guidance:
            "Create a Personal Access Token (PAT) with the **trade** scope in the Deriv \
             developer dashboard, and set your new application id as `DERIV_APP_ID` on the \
             server. The token rides as `api_key`; leave `api_secret` empty. New to Deriv? \
             Sign up through the platform's partner link so your account earns you (and us) the \
             partner commission from day one.",
    },
];

/// `POST /brokers`
#[derive(Debug, Deserialize)]
pub struct ConnectRequest {
    /// Which broker. Must be one of [`KNOWN_VENUES`].
    pub venue: String,
    /// The user's name for this account, so two accounts on one venue are
    /// distinguishable in a bot list.
    pub label: String,
    /// The exchange API key. Read once, sealed, and never stored in plaintext.
    pub api_key: String,
    /// The exchange API secret. Same treatment.
    pub api_secret: String,
}

/// One account, as a client sees it.
///
/// There is deliberately no field that could hold a key, an OTP, or an
/// authenticated WebSocket URL. A response type that cannot carry one is a
/// response type that cannot leak one, whatever a later edit to a handler does.
#[derive(Debug, Serialize)]
pub struct BrokerAccountResponse {
    /// The broker account id.
    pub id: String,
    /// Lowercase venue name.
    pub venue: String,
    /// The user's name for it.
    pub label: String,
    /// `pending`, `verified` or `invalid`.
    pub status: String,
    /// Whether this account may be used to start a live bot.
    ///
    /// Derived from `status == "verified"`, and sent as its own field because it
    /// is the question the UI actually asks -- "can I press Start?" -- and a
    /// client deriving it from a status string is a client that breaks the day a
    /// fourth status is added.
    pub may_trade: bool,
    /// What the venue said the key may do, verbatim, or `null` before a check.
    pub permissions: Value,
    /// The Deriv accounts this token can see, when the venue is Deriv and a check
    /// has run. Empty for other venues and before the first check.
    ///
    /// Each entry has `account_id`, `account_type`, `is_demo`, `group`,
    /// `balance`, `currency`, `status`, and `selected`. This is the list the UI
    /// renders, and the id the user picks for trading.
    pub deriv_accounts: Vec<DerivAccountResponse>,
    /// The Deriv account id currently selected for trading on this row.
    pub selected_deriv_account_id: Option<String>,
    /// `demo` or `real` for the selected Deriv account.
    pub deriv_environment: Option<String>,
    /// When the selected Deriv account was last authenticated over a verified
    /// OTP WebSocket session, unix nanos.
    pub deriv_last_sync_at: Option<i64>,
    /// When it was last checked against the venue, unix nanos.
    pub last_verified_at: Option<i64>,
    /// Why the last check failed. Never a credential.
    pub last_error: Option<String>,
    /// When it was connected, unix nanos.
    pub created_at: i64,
}

/// One Deriv trading account the token can see.
#[derive(Debug, Clone, Serialize)]
pub struct DerivAccountResponse {
    /// The Deriv account id (`DOT...`, `VRTC...`, `CR...`).
    pub account_id: String,
    /// Authoritative account type from Deriv: `demo` or `real`.
    pub account_type: String,
    /// Whether this is a demo/virtual account.
    pub is_demo: bool,
    /// The account group the venue reported, when known.
    pub group: Option<String>,
    /// Balance reported by the venue's account list (or last verified balance).
    pub balance: Option<f64>,
    /// The account currency, when known.
    pub currency: Option<String>,
    /// The account status the venue reported.
    pub status: Option<String>,
    /// Whether this is the active selection for its broker row.
    pub selected: bool,
}

/// Persisted Deriv account record inside `broker_accounts.permissions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct StoredDerivAccount {
    pub account_id: String,
    #[serde(default)]
    pub account_type: Option<String>,
    #[serde(default)]
    pub is_demo: bool,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub balance: Option<f64>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
}

impl StoredDerivAccount {
    pub(crate) fn environment(&self) -> &'static str {
        if self.is_demo { "demo" } else { "real" }
    }

    pub(crate) fn response(&self, selected_id: Option<&str>) -> DerivAccountResponse {
        DerivAccountResponse {
            account_id: self.account_id.clone(),
            account_type: self.environment().to_string(),
            is_demo: self.is_demo,
            group: self.group.clone(),
            balance: self.balance,
            currency: self.currency.clone(),
            status: self.status.clone(),
            selected: selected_id == Some(self.account_id.as_str()),
        }
    }
}

/// One Deriv broker connection with its discovered accounts and selection.
#[derive(Debug, Clone, Serialize)]
pub struct DerivAccountsView {
    pub broker_account_id: String,
    pub label: String,
    pub status: String,
    pub last_error: Option<String>,
    pub accounts: Vec<DerivAccountResponse>,
    pub selected_account_id: Option<String>,
    pub environment: Option<String>,
    pub last_sync_at: Option<i64>,
    pub authenticated: bool,
    pub authenticated_account_id: Option<String>,
    pub authenticated_environment: Option<String>,
}

/// `POST /brokers/deriv/accounts/select` body.
#[derive(Debug, Clone, Deserialize)]
pub struct SelectDerivAccountRequest {
    /// The Deriv broker connection (the `/brokers` row id). Defaults to the
    /// first verified Deriv connection on the profile.
    pub broker_account_id: Option<String>,
    /// The Deriv account id from the discovered list.
    pub account_id: String,
    /// Real accounts require explicit confirmation; omitted/false refuses.
    #[serde(default)]
    pub confirm_real: bool,
}

/// `POST /brokers/deriv/accounts/connect` body.
#[derive(Debug, Clone, Deserialize)]
pub struct ConnectDerivAccountRequest {
    /// The Deriv broker connection. Defaults to the first verified one.
    pub broker_account_id: Option<String>,
    /// Optional account id to select and authenticate. When omitted the current
    /// selection (or the demo default) is used.
    pub account_id: Option<String>,
    /// Required when the request selects a real account.
    #[serde(default)]
    pub confirm_real: bool,
}

/// `GET /brokers/deriv/accounts/active` query.
#[derive(Debug, Clone, Deserialize)]
pub struct ActiveDerivQuery {
    pub broker_account_id: Option<String>,
}

/// The resolved Deriv account selection used by orders and bots.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DerivSelection {
    pub account_id: String,
    pub is_demo: bool,
    pub environment: String,
    pub currency: String,
    pub balance: Option<f64>,
}

/// One broker the platform supports.
#[derive(Debug, Serialize)]
pub struct AvailableBrokerResponse {
    /// Lowercase venue name, which `POST /brokers` takes.
    pub venue: String,
    /// Display name.
    pub name: String,
    /// Where to create a key.
    pub keys_url: String,
    /// What to tick on that page, and what not to.
    pub guidance: String,
    /// Whether live trading needs the per-venue opt-in as well as an account.
    pub requires_venue_opt_in: bool,
    /// The partner referral link for new accounts (Deriv track 1), when the
    /// deployment sets `DERIV_REFERRAL_URL`. Null everywhere else.
    pub referral_url: Option<String>,
}

/// The result of a disconnect.
#[derive(Debug, Serialize)]
pub struct DisconnectResponse {
    /// The account that is gone.
    pub id: String,
    /// Bots whose kill switch was thrown as a result.
    ///
    /// Empty is a normal answer and not a failure: it means nothing was running
    /// on that account.
    pub bots_killed: Vec<String>,
}

/// `GET /brokers`
///
/// # Errors
/// 503 without a database.
pub async fn list(
    State(state): State<AppState>,
    user: UserContext,
) -> Result<Json<Vec<BrokerAccountResponse>>, ApiError> {
    let database = database(&state)?;
    let rows = db::broker_accounts::list_broker_accounts(database.pool(), user.user_id).await?;
    Ok(Json(rows.iter().map(respond).collect()))
}

/// `GET /brokers/{id}`
///
/// # Errors
/// 404 when the account does not exist or belongs to someone else; 503 without a
/// database.
pub async fn get(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
) -> Result<Json<BrokerAccountResponse>, ApiError> {
    let database = database(&state)?;
    let id = parse_id(&id)?;
    let row = db::broker_accounts::get_broker_account(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such broker account"))?;
    Ok(Json(respond(&row)))
}

/// `GET /brokers/available`
///
/// The brokers a user may pick. Public in the sense that it names no user and
/// holds no secret, but behind a token like the rest of `/brokers`: a client
/// that has not signed in has nowhere to put the answer.
pub async fn available() -> Json<Vec<AvailableBrokerResponse>> {
    Json(
        KNOWN_VENUES
            .iter()
            .filter_map(|venue| describe(venue))
            .map(|description| AvailableBrokerResponse {
                venue: description.venue.to_string(),
                name: description.name.to_string(),
                keys_url: description.keys_url.to_string(),
                guidance: description.guidance.to_string(),
                // The opt-in is per venue and separate from the account, on
                // purpose: consent to trade a venue is not the same decision as
                // connecting a key, and revoking one should not require the
                // other.
                requires_venue_opt_in: true,
                referral_url: (description.venue == "deriv")
                    .then(|| std::env::var("DERIV_REFERRAL_URL").ok())
                    .flatten(),
            })
            .collect(),
    )
}

/// `POST /brokers`
///
/// Seals the key, stores it, and then checks it against the venue. The order
/// matters: the row exists before the check, so a check that fails leaves an
/// account the user can see, diagnose and re-verify, rather than a request that
/// failed and told them nothing about where their key went.
///
/// # Errors
/// 404 for a venue with no adapter; 422 for a malformed or unusable key, naming
/// every reason at once; 503 without a database or without a vault configured.
pub async fn connect(
    State(state): State<AppState>,
    user: UserContext,
    ApiJson(request): ApiJson<ConnectRequest>,
) -> Result<(StatusCode, Json<BrokerAccountResponse>), ApiError> {
    let database = database(&state)?;
    let vault = vault(&state)?;

    let venue = known(&request.venue)?;
    let label = checked_label(&request.label)?;
    let (api_key, api_secret) = checked_credentials(&venue, &request.api_key, &request.api_secret)?;

    let scope = SecretScope::new(user.user_id, &venue);
    let credentials =
        trading_engine::ExchangeCredentials::from_parts(&venue, &api_key, &api_secret);
    let sealed = vault.seal_credentials(&scope, &credentials)?;

    let id = db::broker_accounts::create_broker_account(
        database.pool(),
        user.user_id,
        &db::broker_accounts::NewBrokerAccount {
            venue: &venue,
            label: &label,
            key_ciphertext: sealed.key_ciphertext,
            secret_ciphertext: sealed.secret_ciphertext,
            kek_fingerprint: &sealed.kek_fingerprint,
        },
    )
    .await?
    .ok_or_else(|| {
        ApiError::coded(
            StatusCode::CONFLICT,
            "BROKER_LABEL_TAKEN",
            format!("you already have a {venue} account labelled `{label}`"),
        )
    })?;

    // Logged without the key, the label, or the venue's answer. What an operator
    // needs from this line is that somebody connected an exchange account and
    // which of our rows it is; everything else is in the audit trail, which is
    // owner-scoped.
    tracing::info!(%id, %venue, %user.user_id, "a user connected a broker account");

    let outcome = check_and_record(&state, database, user.user_id, id, &venue, credentials).await;

    let row = db::broker_accounts::get_broker_account(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::internal("the account just stored could not be read back"))?;

    match outcome {
        // Stored, checked, and refused by the venue or by policy. This is a 422
        // with the account in the body's detail: the row exists and is visible
        // in `GET /brokers`, so answering 201 would claim a working account and
        // answering nothing would hide the diagnosis.
        Err(error) => Err(error.with_details(json!({
            "broker_account": respond(&row),
        }))),
        Ok(()) => Ok((StatusCode::CREATED, Json(respond(&row)))),
    }
}

/// `POST /brokers/{id}/verify`
///
/// Re-check a stored account against the venue. The key is opened, used, and
/// dropped; the only thing that changes is the row's status.
///
/// # Errors
/// 404 when the account is not the caller's; 422 when the venue refuses it, with
/// the account in the detail so a UI can render the state it just wrote.
pub async fn verify(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
) -> Result<Json<BrokerAccountResponse>, ApiError> {
    let database = database(&state)?;
    let vault = vault(&state)?;
    let id = parse_id(&id)?;

    let stored = db::broker_accounts::broker_account_secrets(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such broker account"))?;

    let scope = SecretScope::new(user.user_id, &stored.venue);
    let credentials = vault.open_credentials(
        &scope,
        &SealedCredentials {
            key_ciphertext: stored.key_ciphertext,
            secret_ciphertext: stored.secret_ciphertext,
            kek_fingerprint: stored.kek_fingerprint,
        },
    )?;

    let venue = stored.venue.clone();
    check_and_record(&state, database, user.user_id, id, &venue, credentials).await?;

    let row = db::broker_accounts::get_broker_account(database.pool(), user.user_id, id)
        .await?
        .ok_or_else(|| ApiError::internal("the account just checked could not be read back"))?;
    Ok(Json(respond(&row)))
}

/// `DELETE /brokers/{id}`
///
/// Kills the running bots that trade this account, then removes it. That order
/// is deliberate and the same as `venue_routes::revoke`: a disconnect that only
/// changed what *future* bots may do would leave a running bot placing real
/// orders on an account its owner has just withdrawn, and "I disconnected it and
/// it kept trading" is the failure this endpoint exists to prevent.
///
/// # Errors
/// 404 when the account does not exist or is not the caller's; 503 without a
/// database.
pub async fn disconnect(
    State(state): State<AppState>,
    user: UserContext,
    Path(id): Path<String>,
) -> Result<Json<DisconnectResponse>, ApiError> {
    let database = database(&state)?;
    let id = parse_id(&id)?;

    if db::broker_accounts::get_broker_account(database.pool(), user.user_id, id)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found("no such broker account"));
    }

    // Acted on before the delete, so the kill switch cannot be lost to a failed
    // delete. The other order would leave orders flowing for the length of a
    // database round trip after the owner asked for them to stop.
    let killed = state.bots.kill_broker_account(user.user_id, id);

    let removed =
        db::broker_accounts::delete_broker_account(database.pool(), user.user_id, id).await?;
    if !removed {
        // Another request removed it between the read and the delete. The bots
        // are already stopped, which is the safe direction, so this is a 404
        // rather than a rollback.
        return Err(ApiError::not_found("no such broker account"));
    }

    for bot_id in &killed {
        db::bots::set_status(database.pool(), user.user_id, *bot_id, "killed").await?;
    }

    tracing::info!(
        %id,
        %user.user_id,
        bots = killed.len(),
        "a user disconnected a broker account"
    );

    Ok(Json(DisconnectResponse {
        id: id.to_string(),
        bots_killed: killed.into_iter().map(|bot| bot.to_string()).collect(),
    }))
}

/// Find one of the user's Deriv connections. An explicit id must name a Deriv
/// row; otherwise prefer the first verified Deriv row, then the first Deriv row.
async fn find_deriv_row(
    database: &db::Database,
    user_id: Uuid,
    raw: Option<&str>,
) -> Result<db::broker_accounts::BrokerAccountRow, ApiError> {
    if let Some(raw) = raw.map(str::trim).filter(|v| !v.is_empty()) {
        let id = parse_id(raw)?;
        let row = db::broker_accounts::get_broker_account(database.pool(), user_id, id)
            .await?
            .ok_or_else(|| ApiError::not_found("no such broker account"))?;
        if row.venue != "deriv" {
            return Err(ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "VENUE_MISMATCH",
                "this broker account is not a Deriv account",
            ));
        }
        return Ok(row);
    }
    let rows = db::broker_accounts::list_broker_accounts(database.pool(), user_id).await?;
    let mut deriv: Vec<_> = rows.into_iter().filter(|r| r.venue == "deriv").collect();
    if deriv.is_empty() {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "BROKER_NOT_CONNECTED",
            "no Deriv account is connected on your profile",
        ));
    }
    if let Some(pos) = deriv.iter().position(|r| r.status == "verified") {
        return Ok(deriv.swap_remove(pos));
    }
    Ok(deriv.remove(0))
}

/// Build a Deriv accounts view, persisting a default demo selection when the
/// row has discovered accounts but no selection yet.
async fn load_deriv_view(
    database: &db::Database,
    user_id: Uuid,
    row: &db::broker_accounts::BrokerAccountRow,
) -> Result<DerivAccountsView, ApiError> {
    let view = deriv_accounts_view(row);
    if view.selected_account_id.is_none() {
        if let Ok(selection) = resolve_deriv_selection(&row.permissions, None) {
            let updated =
                apply_deriv_selection(database, user_id, row, &selection.account_id, false).await?;
            return Ok(deriv_accounts_view(&updated));
        }
    }
    Ok(view)
}

/// Persist an explicit account selection on a Deriv connection. A real account
/// requires `confirm_real == true`; a demo account never does.
async fn apply_deriv_selection(
    database: &db::Database,
    user_id: Uuid,
    row: &db::broker_accounts::BrokerAccountRow,
    account_id: &str,
    confirm_real: bool,
) -> Result<db::broker_accounts::BrokerAccountRow, ApiError> {
    let accounts = stored_deriv_accounts(&row.permissions);
    let account = accounts
        .iter()
        .find(|a| a.account_id == account_id)
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "DERIV_ACCOUNT_INVALID",
                format!("`{account_id}` is not one of the Deriv accounts this token can trade"),
            )
        })?;
    if account.status.as_deref() == Some("inactive") {
        return Err(ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "DERIV_ACCOUNT_INACTIVE",
            format!("Deriv account `{account_id}` is inactive"),
        ));
    }
    if !account.is_demo && !confirm_real {
        return Err(ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "DERIV_REAL_CONFIRMATION_REQUIRED",
            "selecting a real Deriv account requires explicit confirmation (confirm_real: true)",
        ));
    }
    let mut permissions = if row.permissions.is_object() {
        row.permissions.clone()
    } else {
        json!({})
    };
    let map = permissions.as_object_mut().expect("object");
    map.insert(
        "selected_deriv_account_id".into(),
        Value::String(account.account_id.clone()),
    );
    map.insert(
        "selected_deriv_environment".into(),
        Value::String(account.environment().to_string()),
    );
    map.insert(
        "account_id".into(),
        Value::String(account.account_id.clone()),
    );
    map.insert(
        "account_type".into(),
        Value::String(if account.is_demo { "virtual" } else { "real" }.to_string()),
    );
    // A changed selection is not authenticated until a fresh OTP session proves
    // it; only keep the proof when the same account was already verified.
    let same_authenticated = map
        .get("deriv_authenticated_account_id")
        .and_then(Value::as_str)
        == Some(account.account_id.as_str())
        && map
            .get("deriv_authenticated_environment")
            .and_then(Value::as_str)
            == Some(account.environment());
    if !same_authenticated {
        map.remove("deriv_authenticated_account_id");
        map.remove("deriv_authenticated_environment");
    }
    db::broker_accounts::set_broker_account_status(
        database.pool(),
        user_id,
        row.id,
        &row.status,
        &permissions,
        row.last_error.as_deref(),
    )
    .await?;
    db::broker_accounts::get_broker_account(database.pool(), user_id, row.id)
        .await?
        .ok_or_else(|| ApiError::internal("the broker account just updated could not be read back"))
}

/// `GET /brokers/deriv/accounts`: every Deriv connection with its discovered
/// accounts, selection, environment, and last verified sync.
pub async fn list_deriv_accounts(
    State(state): State<AppState>,
    user: UserContext,
) -> Result<Json<Vec<DerivAccountsView>>, ApiError> {
    let database = database(&state)?;
    let rows = db::broker_accounts::list_broker_accounts(database.pool(), user.user_id).await?;
    let mut out = Vec::new();
    for row in rows.iter().filter(|r| r.venue == "deriv") {
        out.push(load_deriv_view(database, user.user_id, row).await?);
    }
    Ok(Json(out))
}

/// `GET /brokers/deriv/accounts/active`: the active Deriv account selection.
pub async fn active_deriv_account(
    State(state): State<AppState>,
    user: UserContext,
    Query(query): Query<ActiveDerivQuery>,
) -> Result<Json<DerivAccountsView>, ApiError> {
    let database = database(&state)?;
    let row = find_deriv_row(database, user.user_id, query.broker_account_id.as_deref()).await?;
    let view = load_deriv_view(database, user.user_id, &row).await?;
    resolve_deriv_selection(&row.permissions, None)?;
    Ok(Json(view))
}

/// `POST /brokers/deriv/accounts/select`: explicitly choose demo or (with
/// confirmation) real, and persist the account id and environment.
pub async fn select_deriv_account(
    State(state): State<AppState>,
    user: UserContext,
    ApiJson(body): ApiJson<SelectDerivAccountRequest>,
) -> Result<Json<DerivAccountsView>, ApiError> {
    let database = database(&state)?;
    let row = find_deriv_row(database, user.user_id, body.broker_account_id.as_deref()).await?;
    let updated = apply_deriv_selection(
        database,
        user.user_id,
        &row,
        body.account_id.trim(),
        body.confirm_real,
    )
    .await?;
    Ok(Json(deriv_accounts_view(&updated)))
}

/// `POST /brokers/deriv/accounts/connect`: select (if asked), request a fresh
/// account-specific OTP, connect to the exact issued websocket URL, read the
/// balance, verify the authenticated loginid/environment/currency, and persist
/// the proof. Never returns the PAT, OTP, or authenticated URL.
pub async fn connect_deriv_account(
    State(state): State<AppState>,
    user: UserContext,
    ApiJson(body): ApiJson<ConnectDerivAccountRequest>,
) -> Result<Json<DerivAccountsView>, ApiError> {
    let database = database(&state)?;
    let mut row = find_deriv_row(database, user.user_id, body.broker_account_id.as_deref()).await?;
    if let Some(account_id) = body.account_id.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        row = apply_deriv_selection(
            database,
            user.user_id,
            &row,
            account_id,
            body.confirm_real,
        )
        .await?;
    }
    let selection = resolve_deriv_selection(&row.permissions, None)?;
    let vault = vault(&state)?;
    let stored = db::broker_accounts::broker_account_secrets(database.pool(), user.user_id, row.id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such broker account"))?;
    let scope = SecretScope::new(user.user_id, &stored.venue);
    let credentials = vault
        .open_credentials(
            &scope,
            &SealedCredentials {
                key_ciphertext: stored.key_ciphertext,
                secret_ciphertext: stored.secret_ciphertext,
                kek_fingerprint: stored.kek_fingerprint,
            },
        )
        .map_err(|e| {
            ApiError::unavailable(format!("the stored credential could not be opened: {e}"))
        })?;

    let adapter = trading_engine::deriv::DerivAdapter::new(
        ::market_data::deriv_trade::DerivTradingGateway::from_env(),
        selection.account_id.clone(),
        credentials.key().to_string(),
        "R_75",
        selection.currency.clone(),
    )
    .with_environment(selection.environment.clone());
    let verified = adapter.verify_account().await.map_err(|e| {
        ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "DERIV_CONNECT_FAILED",
            format!("the selected Deriv account could not be authenticated: {e}"),
        )
    })?;
    if verified.account_id != selection.account_id
        || verified.environment != selection.environment
        || (selection.environment == "demo") != selection.is_demo
    {
        return Err(ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "DERIV_ENVIRONMENT_MISMATCH",
            "the authenticated Deriv account does not match the selected account/environment",
        ));
    }

    let mut permissions = if row.permissions.is_object() {
        row.permissions.clone()
    } else {
        json!({})
    };
    let map = permissions.as_object_mut().expect("object");
    if let Some(accounts) = map.get_mut("deriv_accounts").and_then(Value::as_array_mut) {
        if let Some(entry) = accounts.iter_mut().find(|a| {
            a.get("account_id").and_then(Value::as_str) == Some(selection.account_id.as_str())
        }) {
            if let Some(obj) = entry.as_object_mut() {
                obj.insert("balance".into(), serde_json::json!(verified.balance));
                if let Some(currency) = &verified.currency {
                    obj.insert("currency".into(), Value::String(currency.clone()));
                }
                obj.insert(
                    "account_type".into(),
                    Value::String(verified.environment.clone()),
                );
                obj.insert("is_demo".into(), Value::Bool(verified.environment == "demo"));
            }
        }
    }
    let sync_at = chrono::Utc::now()
        .timestamp_nanos_opt()
        .unwrap_or_else(|| chrono::Utc::now().timestamp_micros() * 1_000);
    map.insert("deriv_last_sync_at".into(), Value::from(sync_at));
    map.insert(
        "deriv_authenticated_account_id".into(),
        Value::String(verified.account_id.clone()),
    );
    map.insert(
        "deriv_authenticated_environment".into(),
        Value::String(verified.environment.clone()),
    );
    db::broker_accounts::set_broker_account_status(
        database.pool(),
        user.user_id,
        row.id,
        "verified",
        &permissions,
        None,
    )
    .await?;
    let updated = db::broker_accounts::get_broker_account(database.pool(), user.user_id, row.id)
        .await?
        .ok_or_else(|| ApiError::internal("the broker account just updated could not be read back"))?;
    Ok(Json(deriv_accounts_view(&updated)))
}

/// Check a key against its venue and write the answer down.
///
/// The one place a venue check happens, so `connect` and `verify` cannot drift
/// on what a refusal means or on what gets stored when one occurs.
async fn check_and_record(
    state: &AppState,
    database: &db::Database,
    user_id: Uuid,
    id: Uuid,
    venue: &str,
    credentials: trading_engine::ExchangeCredentials,
) -> Result<(), ApiError> {
    let check = match venue {
        "binance" => {
            BinanceRest::for_account(&state.binance_base_url, credentials)
                .verify_credentials()
                .await
        }
        // Testnet has its own base URL and its own gate venue: never send a
        // demo key to a deployment mirror or authorize it as mainnet Binance.
        "binance_testnet" => {
            BinanceRest::for_account_on(
                trading_engine::binance::TESTNET,
                "binance_testnet",
                credentials,
            )
            .verify_credentials()
            .await
        }
        // Deriv has one token, not a key/secret pair: it rides `api_key`.
        // The REST accounts list validates the token and returns every options
        // trading account it can see. A single token can open more than one
        // account (demo and real under one login, several demo accounts, and so
        // on), so the platform stores the full list and lets the user pick the
        // account instead of collapsing it to the first one.
        "deriv" => {
            let client = ::market_data::deriv::DerivClient::from_env();
            client
                .authorize(credentials.key())
                .await
                .map(|info| {
                    // Default to a demo account when the token opens one; never
                    // collapse a demo+real token onto the first real entry.
                    let default = info
                        .demo_account()
                        .cloned()
                        .or_else(|| info.first_active.clone())
                        .or_else(|| info.accounts.first().cloned());
                    let default_account = default.as_ref().map(|a| a.account_id.clone());
                    let default_type = default
                        .as_ref()
                        .map(|a| if a.is_demo { "virtual" } else { "real" })
                        .unwrap_or("real");
                    let deriv_accounts_for_check: Vec<trading_engine::deriv::DerivAccountWire> = info
                        .accounts
                        .iter()
                        .map(|a| trading_engine::deriv::DerivAccountWire {
                            account_id: a.account_id.clone(),
                            currency: a.currency.clone(),
                            account_type: Some(if a.is_demo { "demo" } else { "real" }.to_string()),
                            group: a.group.clone(),
                            balance: a.balance,
                            status: a.status.clone(),
                        })
                        .collect();

                    trading_engine::AccountCheck {
                        can_trade: info.scopes.iter().any(|s| s == "trade"),
                        // A Deriv API token cannot move funds out -- the platform's
                        // favourite answer, and Deriv's only one.
                        can_withdraw: false,
                        can_deposit: false,
                        account_type: Some(default_type.to_string()),
                        permissions: info.scopes,
                        account_id: default_account,
                        // The full list, kept verbatim so the UI and the adapter can
                        // choose an account explicitly.
                        deriv_accounts: deriv_accounts_for_check,
                        maker_commission: None,
                        taker_commission: None,
                    }
                })
                .map_err(|e| trading_engine::ExecutionError::Transport(e.to_string()))
        }
        // Unreachable while `known` and this match agree, and an error rather
        // than a panic because the day they stop agreeing should be a refused
        // connection, not a dead process holding a user's key.
        other => {
            return Err(ApiError::coded(
                StatusCode::NOT_IMPLEMENTED,
                "VENUE_CHECK_UNSUPPORTED",
                format!("there is no credential check for `{other}`"),
            ));
        }
    };

    let existing = db::broker_accounts::get_broker_account(database.pool(), user_id, id)
        .await?
        .map(|row| row.permissions);
    let (status, permissions, error, refusals) = match check {
        Err(execution) => {
            let message = execution.to_string();
            ("invalid", json!({}), Some(message.clone()), vec![message])
        }
        Ok(check) => {
            let refusals = check.refusals();
            let status = if refusals.is_empty() {
                "verified"
            } else {
                "invalid"
            };
            (
                status,
                permissions_json(&check, existing.as_ref()),
                refusals.first().cloned(),
                refusals,
            )
        }
    };

    db::broker_accounts::set_broker_account_status(
        database.pool(),
        user_id,
        id,
        status,
        &permissions,
        error.as_deref(),
    )
    .await?;

    if refusals.is_empty() {
        tracing::info!(%id, %venue, "a broker account was verified against the venue");
        return Ok(());
    }

    tracing::warn!(
        %id,
        %venue,
        // The reasons, which are ours and the venue's words -- never the key.
        reasons = %refusals.join("; "),
        "a broker account was refused"
    );

    Err(ApiError::coded(
        StatusCode::UNPROCESSABLE_ENTITY,
        "BROKER_CREDENTIALS_REFUSED",
        format!(
            "the {venue} account could not be used: {}",
            refusals.join("; ")
        ),
    ))
}

/// The venue's answer, as stored JSON. Never carries the key.
fn permissions_json(check: &AccountCheck, existing: Option<&Value>) -> Value {
    let mut m = serde_json::Map::new();
    m.insert("can_trade".into(), serde_json::Value::Bool(check.can_trade));
    m.insert("can_withdraw".into(), serde_json::Value::Bool(check.can_withdraw));
    m.insert("can_deposit".into(), serde_json::Value::Bool(check.can_deposit));
    if let Some(account_type) = &check.account_type {
        m.insert(
            "account_type".into(),
            serde_json::Value::String(account_type.clone()),
        );
    }
    m.insert("permissions".into(), serde_json::to_value(&check.permissions).unwrap());
    if let Some(account_id) = &check.account_id {
        m.insert(
            "account_id".into(),
            serde_json::Value::String(account_id.clone()),
        );
    }
    if let Some(maker) = check.maker_commission {
        if let Some(n) = serde_json::Number::from_f64(maker) {
            m.insert("maker_commission".into(), serde_json::Value::Number(n));
        }
    }
    if let Some(taker) = check.taker_commission {
        if let Some(n) = serde_json::Number::from_f64(taker) {
            m.insert("taker_commission".into(), serde_json::Value::Number(n));
        }
    }
    // The full Deriv account list, when the venue is Deriv. This is what lets
    // the UI show every account the token can see, and what lets the adapter
    // pick one by id instead of defaulting to the first.
    if !check.deriv_accounts.is_empty() {
        let existing_accounts = existing
            .map(stored_deriv_accounts)
            .unwrap_or_default();
        let accounts: Vec<StoredDerivAccount> = check
            .deriv_accounts
            .iter()
            .map(|wire| {
                let is_demo = wire
                    .account_type
                    .as_deref()
                    .map(|t| t.eq_ignore_ascii_case("demo") || t.eq_ignore_ascii_case("virtual"))
                    .unwrap_or(false);
                let previous_balance = existing_accounts
                    .iter()
                    .find(|a| a.account_id == wire.account_id)
                    .and_then(|a| a.balance);
                StoredDerivAccount {
                    account_id: wire.account_id.clone(),
                    account_type: Some(if is_demo { "demo" } else { "real" }.to_string()),
                    is_demo,
                    group: wire.group.clone(),
                    balance: wire.balance.or(previous_balance),
                    currency: wire.currency.clone(),
                    status: wire.status.clone(),
                }
            })
            .collect();
        let empty_permissions = Value::Null;
        let existing = existing.unwrap_or(&empty_permissions);
        // Preserve an explicit selection while it still exists; otherwise
        // default to a demo account. Never silently select a real account.
        let stored_env = existing
            .get("selected_deriv_environment")
            .and_then(Value::as_str)
            .map(str::to_string);
        let stored_selected = existing
            .get("selected_deriv_account_id")
            .and_then(Value::as_str)
            .and_then(|id| accounts.iter().find(|a| a.account_id == id))
            .filter(|a| a.is_demo || stored_env.as_deref() == Some("real"))
            .map(|a| a.account_id.clone());
        let selected = stored_selected
            .or_else(|| {
                accounts
                    .iter()
                    .find(|a| a.is_demo && a.status.as_deref() != Some("inactive"))
                    .or_else(|| accounts.iter().find(|a| a.is_demo))
                    .map(|a| a.account_id.clone())
            });
        if let Some(selected_id) = &selected {
            let selected_account = accounts
                .iter()
                .find(|a| &a.account_id == selected_id)
                .expect("selection was checked against the list");
            m.insert(
                "selected_deriv_account_id".into(),
                serde_json::Value::String(selected_id.clone()),
            );
            m.insert(
                "selected_deriv_environment".into(),
                serde_json::Value::String(selected_account.environment().to_string()),
            );
            m.insert(
                "account_id".into(),
                serde_json::Value::String(selected_id.clone()),
            );
        }
        let auth_id = existing
            .get("deriv_authenticated_account_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let auth_env = existing
            .get("deriv_authenticated_environment")
            .and_then(Value::as_str)
            .map(str::to_string);
        let selected_env = selected.as_deref().and_then(|id| {
            accounts
                .iter()
                .find(|a| a.account_id == id)
                .map(StoredDerivAccount::environment)
        });
        if let (Some(auth_id), Some(auth_env)) = (auth_id.clone(), auth_env.clone()) {
            if selected.as_deref() == Some(auth_id.as_str())
                && selected_env == Some(auth_env.as_str())
            {
                m.insert(
                    "deriv_authenticated_account_id".into(),
                    serde_json::Value::String(auth_id),
                );
                m.insert(
                    "deriv_authenticated_environment".into(),
                    serde_json::Value::String(auth_env),
                );
                if let Some(sync) = existing.get("deriv_last_sync_at").and_then(Value::as_i64) {
                    m.insert("deriv_last_sync_at".into(), serde_json::Value::from(sync));
                }
            }
        }
        m.insert(
            "deriv_accounts".into(),
            serde_json::to_value(&accounts).unwrap_or(Value::Array(Vec::new())),
        );
    }
    serde_json::Value::Object(m)
}

/// Parse the persisted Deriv account list from a row's `permissions`.
pub(crate) fn stored_deriv_accounts(permissions: &Value) -> Vec<StoredDerivAccount> {
    let Some(arr) = permissions.get("deriv_accounts").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| {
            let mut account: StoredDerivAccount = serde_json::from_value(v.clone()).ok()?;
            if let Some(t) = account.account_type.as_deref() {
                if t.eq_ignore_ascii_case("demo") || t.eq_ignore_ascii_case("virtual") {
                    account.is_demo = true;
                }
            }
            account.account_type = Some(account.environment().to_string());
            Some(account)
        })
        .collect()
}

/// The selected account id stored on a row, if it is still present.
pub(crate) fn stored_selected_deriv_account_id(permissions: &Value) -> Option<String> {
    let id = permissions
        .get("selected_deriv_account_id")
        .and_then(Value::as_str)
        .map(str::to_string)?;
    stored_deriv_accounts(permissions)
        .iter()
        .any(|a| a.account_id == id)
        .then_some(id)
}

/// Resolve which Deriv account a trade/bot may use.
///
/// Rules:
/// - explicit id must be in the discovered list;
/// - otherwise use the persisted selection;
/// - otherwise only a demo account may be chosen by default;
/// - a real account is only usable when it was selected with confirmation
///   (`selected_deriv_environment == "real"`).
/// - Never silently fall back to real.
pub(crate) fn resolve_deriv_selection(
    permissions: &Value,
    explicit_account_id: Option<&str>,
) -> Result<DerivSelection, ApiError> {
    let accounts = stored_deriv_accounts(permissions);
    if accounts.is_empty() {
        return Err(ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "DERIV_ACCOUNTS_NOT_DISCOVERED",
            "this Deriv connection has no discovered account list; verify or reconnect it first",
        ));
    }
    let stored_selected = stored_selected_deriv_account_id(permissions);
    let stored_env = permissions
        .get("selected_deriv_environment")
        .and_then(Value::as_str)
        .map(str::to_string);
    let chosen_id = match explicit_account_id {
        Some(id) => {
            if !accounts.iter().any(|a| a.account_id == id) {
                return Err(ApiError::coded(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "DERIV_ACCOUNT_INVALID",
                    format!("`{id}` is not one of the Deriv accounts this token can trade"),
                ));
            }
            id.to_string()
        }
        None => match stored_selected {
            Some(id) => id,
            None => accounts
                .iter()
                .find(|a| a.is_demo && a.status.as_deref() != Some("inactive"))
                .or_else(|| accounts.iter().find(|a| a.is_demo))
                .map(|a| a.account_id.clone())
                .ok_or_else(|| {
                    ApiError::coded(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "DERIV_ACCOUNT_NOT_SELECTED",
                        "no demo Deriv account is available; explicitly select and confirm a real account before trading",
                    )
                })?,
        },
    };
    let account = accounts
        .iter()
        .find(|a| a.account_id == chosen_id)
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "DERIV_ACCOUNT_INVALID",
                format!("`{chosen_id}` is not one of the Deriv accounts this token can trade"),
            )
        })?;
    if account.status.as_deref() == Some("inactive") {
        return Err(ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "DERIV_ACCOUNT_INACTIVE",
            format!("Deriv account `{chosen_id}` is inactive"),
        ));
    }
    let environment = account.environment();
    if let Some(stored) = stored_env.as_deref() {
        if stored != environment {
            return Err(ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "DERIV_ENVIRONMENT_MISMATCH",
                format!(
                    "stored Deriv environment `{stored}` does not match account `{chosen_id}` ({environment})"
                ),
            ));
        }
    }
    if !account.is_demo && stored_env.as_deref() != Some("real") {
        return Err(ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "DERIV_REAL_CONFIRMATION_REQUIRED",
            "real Deriv trading requires explicitly selecting the real account with confirmation",
        ));
    }
    Ok(DerivSelection {
        account_id: account.account_id.clone(),
        is_demo: account.is_demo,
        environment: environment.to_string(),
        currency: account.currency.clone().unwrap_or_else(|| "USD".to_string()),
        balance: account.balance,
    })
}

/// Build the client-facing view of one Deriv connection.
pub(crate) fn deriv_accounts_view(row: &db::broker_accounts::BrokerAccountRow) -> DerivAccountsView {
    let accounts = stored_deriv_accounts(&row.permissions);
    let selected_id = stored_selected_deriv_account_id(&row.permissions);
    let environment = selected_id
        .as_deref()
        .and_then(|id| accounts.iter().find(|a| a.account_id == id))
        .map(|a| a.environment().to_string());
    let last_sync_at = row
        .permissions
        .get("deriv_last_sync_at")
        .and_then(Value::as_i64);
    let auth_id = row
        .permissions
        .get("deriv_authenticated_account_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let auth_env = row
        .permissions
        .get("deriv_authenticated_environment")
        .and_then(Value::as_str)
        .map(str::to_string);
    let authenticated = selected_id.is_some()
        && auth_id == selected_id
        && auth_env.is_some()
        && auth_env == environment;
    DerivAccountsView {
        broker_account_id: row.id.to_string(),
        label: row.label.clone(),
        status: row.status.clone(),
        last_error: row.last_error.clone(),
        accounts: accounts
            .iter()
            .map(|a| a.response(selected_id.as_deref()))
            .collect(),
        selected_account_id: selected_id,
        environment,
        last_sync_at,
        authenticated,
        authenticated_account_id: auth_id,
        authenticated_environment: auth_env,
    }
}

/// Build the client-facing view of a stored row.
pub(crate) fn respond(row: &db::broker_accounts::BrokerAccountRow) -> BrokerAccountResponse {
    let accounts = stored_deriv_accounts(&row.permissions);
    let selected_id = stored_selected_deriv_account_id(&row.permissions);
    let deriv_environment = selected_id
        .as_deref()
        .and_then(|id| accounts.iter().find(|a| a.account_id == id))
        .map(|a| a.environment().to_string());
    let deriv_last_sync_at = row
        .permissions
        .get("deriv_last_sync_at")
        .and_then(Value::as_i64);
    BrokerAccountResponse {
        id: row.id.to_string(),
        venue: row.venue.clone(),
        label: row.label.clone(),
        status: row.status.clone(),
        may_trade: may_trade(&row.status),
        permissions: row.permissions.clone(),
        deriv_accounts: accounts
            .iter()
            .map(|a| a.response(selected_id.as_deref()))
            .collect(),
        selected_deriv_account_id: selected_id,
        deriv_environment,
        deriv_last_sync_at,
        last_verified_at: row.last_verified_at,
        last_error: row.last_error.clone(),
        created_at: row.created_at,
    }
}

/// Whether a status permits starting a live bot.
///
/// One function, because it is asked in two places that must agree -- the
/// response body and `bot_routes::start_live` -- and a client told
/// `may_trade: true` by one and refused by the other is a bug report nobody can
/// reproduce.
#[must_use]
pub fn may_trade(status: &str) -> bool {
    status == "verified"
}

/// Look up a venue's description.
fn describe(venue: &str) -> Option<&'static BrokerDescription> {
    SUPPORTED.iter().find(|entry| entry.venue == venue)
}

/// Normalise and validate a venue name.
fn known(raw: &str) -> Result<String, ApiError> {
    let venue = raw.trim().to_ascii_lowercase();
    if KNOWN_VENUES.contains(&venue.as_str()) {
        return Ok(venue);
    }
    Err(ApiError::coded(
        StatusCode::NOT_FOUND,
        "VENUE_UNKNOWN",
        format!(
            "`{raw}` is not a broker this platform can connect. Known: {}",
            KNOWN_VENUES.join(", ")
        ),
    ))
}

/// Validate a label.
fn checked_label(raw: &str) -> Result<String, ApiError> {
    let label = raw.trim();
    if label.is_empty() {
        return Err(ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "BROKER_LABEL_EMPTY",
            "a broker account needs a label: it is how you tell two accounts on one venue apart \
             in a bot list",
        ));
    }
    if label.chars().count() > MAX_LABEL {
        return Err(ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "BROKER_LABEL_TOO_LONG",
            format!("a label may be at most {MAX_LABEL} characters"),
        ));
    }
    Ok(label.to_string())
}

/// Validate a key/secret pair.
///
/// Both problems are reported together: a user fixing one field and being told
/// about the other on the next attempt is the round-trip-per-requirement shape
/// the live gate already avoids.
fn checked_credentials(
    venue: &str,
    api_key: &str,
    api_secret: &str,
) -> Result<(String, String), ApiError> {
    let mut problems: Vec<String> = Vec::new();
    let key = api_key.trim();
    let secret = api_secret.trim();

    if key.is_empty() {
        problems.push("`api_key` is empty".to_string());
    }
    // Deriv authenticates with ONE API token (carried as `api_key`); a
    // secret would be noise. Key/secret venues still require both.
    if secret.is_empty() && venue != "deriv" {
        problems.push("`api_secret` is empty".to_string());
    }
    if key.chars().count() > MAX_CREDENTIAL {
        problems.push(format!(
            "`api_key` is longer than {MAX_CREDENTIAL} characters"
        ));
    }
    if secret.chars().count() > MAX_CREDENTIAL {
        problems.push(format!(
            "`api_secret` is longer than {MAX_CREDENTIAL} characters"
        ));
    }

    if problems.is_empty() {
        return Ok((key.to_string(), secret.to_string()));
    }

    // The detail names the *fields*, never what was in them. A validation error
    // that echoed the value would put a key in a log the moment somebody pasted
    // the wrong thing into the wrong box.
    Err(ApiError::coded(
        StatusCode::UNPROCESSABLE_ENTITY,
        "BROKER_CREDENTIALS_INVALID",
        "the exchange credentials are not usable. Check the key and secret from your exchange's \
         API management page.",
    )
    .with_details(json!({ "problems": problems })))
}

/// Parse an account id from a path.
fn parse_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw.trim()).map_err(|_| {
        ApiError::coded(
            StatusCode::NOT_FOUND,
            "BROKER_NOT_FOUND",
            format!("`{raw}` is not a broker account id"),
        )
    })
}

fn database(state: &AppState) -> Result<&std::sync::Arc<db::Database>, ApiError> {
    state.db.as_ref().ok_or_else(|| {
        ApiError::unavailable("no database configured; broker accounts cannot be managed")
    })
}

fn vault(state: &AppState) -> Result<&std::sync::Arc<trading_engine::SecretVault>, ApiError> {
    state.vault.as_ref().ok_or_else(|| {
        ApiError::unavailable(
            "BROKER_KEK is not set in this deployment, so no exchange credential can be stored \
             or read. Set it to 32 random bytes, base64-encoded.",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_venue_is_a_404_naming_the_known_ones() {
        let error = known("kraken").expect_err("must refuse");
        assert_eq!(error.status(), StatusCode::NOT_FOUND);
        assert_eq!(error.code(), "VENUE_UNKNOWN");
        assert!(error.message().contains("binance"), "{}", error.message());
    }

    #[test]
    fn venue_names_are_normalised() {
        assert_eq!(known("  BINANCE ").expect("known"), "binance");
    }

    /// The two lists are one decision, held in two places.
    ///
    /// `KNOWN_VENUES` is what `/venues` and the opt-in accept; `SUPPORTED` is
    /// what the broker picker shows. A venue in the first and not the second is
    /// a venue a user can opt into trading and cannot connect an account to,
    /// which reads as a broken picker rather than a missing description.
    #[test]
    fn every_known_venue_is_described() {
        for venue in KNOWN_VENUES {
            let description =
                describe(venue).unwrap_or_else(|| panic!("{venue} has no entry in SUPPORTED"));
            assert!(!description.name.is_empty(), "{venue} has no display name");
            assert!(
                description.keys_url.starts_with("https://"),
                "{venue}'s keys_url is not a URL a user can follow: {}",
                description.keys_url
            );
            assert!(!description.guidance.is_empty(), "{venue} has no guidance");
        }
        assert_eq!(
            KNOWN_VENUES.len(),
            SUPPORTED.len(),
            "SUPPORTED describes a venue KNOWN_VENUES does not list, so it can never be reached"
        );
    }

    /// The refusal that makes `docs/15`'s trading-only scoping enforceable.
    #[test]
    fn a_key_that_can_withdraw_is_refused_even_when_it_can_trade() {
        let check = AccountCheck::from_body(&json!({
            "canTrade": true,
            "canWithdraw": true,
            "canDeposit": true,
            "accountType": "SPOT",
            "permissions": ["SPOT"],
        }));
        let refusals = check.refusals();
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        assert!(refusals[0].contains("withdrawal"), "{}", refusals[0]);
    }

    #[test]
    fn a_key_that_cannot_trade_is_refused() {
        let check = AccountCheck::from_body(&json!({
            "canTrade": false,
            "canWithdraw": false,
            "canDeposit": false,
        }));
        let refusals = check.refusals();
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        assert!(refusals[0].contains("trading enabled"), "{}", refusals[0]);
    }

    #[test]
    fn a_trading_only_key_is_accepted() {
        let check = AccountCheck::from_body(&json!({
            "canTrade": true,
            "canWithdraw": false,
            "canDeposit": true,
            "accountType": "SPOT",
            "permissions": ["SPOT"],
            "uid": 1234567,
        }));
        assert!(check.refusals().is_empty(), "{:?}", check.refusals());
        assert_eq!(check.account_id.as_deref(), Some("1234567"));
        assert_eq!(check.account_type.as_deref(), Some("SPOT"));
    }

    /// A body that omits a permission grants nothing.
    ///
    /// The failure this prevents: a venue changing its response shape and this
    /// build reading the missing field as *allowed*. For a check that gates real
    /// money the only safe default is the refusing one.
    #[test]
    fn a_missing_permission_flag_fails_closed() {
        let check = AccountCheck::from_body(&json!({}));
        assert!(!check.can_trade);
        assert!(!check.can_withdraw);
        assert_eq!(check.refusals().len(), 1, "an unknown body must not verify");
    }

    #[test]
    fn a_label_is_required_and_bounded() {
        let empty = checked_label("   ").expect_err("must refuse");
        assert_eq!(empty.code(), "BROKER_LABEL_EMPTY");

        let long = "x".repeat(MAX_LABEL + 1);
        let error = checked_label(&long).expect_err("must refuse");
        assert_eq!(error.code(), "BROKER_LABEL_TOO_LONG");

        assert_eq!(checked_label("  main  ").expect("ok"), "main");
    }

    #[test]
    fn credentials_are_not_echoed_back_in_a_validation_error() {
        // The failure this prevents: `api_key` pasted into the secret box, and
        // the validation message repeating it into a log.
        let error = checked_credentials("binance", "", "SECRET-should-not-appear")
            .expect_err("must refuse");
        assert_eq!(error.code(), "BROKER_CREDENTIALS_INVALID");
        assert!(
            !error.message().contains("SECRET-should-not-appear"),
            "{}",
            error.message()
        );

        // The detail carries field *names*, and the test proves it by checking
        // the rendered detail rather than trusting the comment above: the field
        // that was wrong is named, and the value that was sent is not present
        // anywhere in it.
        let rendered = serde_json::to_string(error.details().expect("a detail")).expect("json");
        assert!(!rendered.contains("SECRET-should-not-appear"), "{rendered}");
        assert!(rendered.contains("api_key"), "{rendered}");
    }

    #[test]
    fn both_credential_problems_are_reported_at_once() {
        let error = checked_credentials("binance", "", "").expect_err("must refuse");
        // Deriv needs no secret: the token alone validates.
        let (key, secret) =
            checked_credentials("deriv", "the-token", "").expect("deriv allows an empty secret");
        assert_eq!(key, "the-token");
        assert!(secret.is_empty());
        let details = error.details().expect("a detail");
        let problems = details["problems"].as_array().expect("an array");
        assert_eq!(problems.len(), 2, "{details}");
    }

    #[test]
    fn may_trade_agrees_with_the_status_the_check_writes() {
        // The pair that must not drift: `connect` writes `verified` and the
        // response says `may_trade: true`. A client told it may trade and then
        // refused by `start_live` is a bug report nobody can reproduce.
        assert!(may_trade("verified"));
        assert!(!may_trade("pending"));
        assert!(!may_trade("invalid"));
        for status in db::broker_accounts::STATUSES {
            assert_eq!(
                may_trade(status),
                status == "verified",
                "may_trade disagrees with the status vocabulary for `{status}`"
            );
        }
    }

    #[test]
    fn a_bad_id_is_a_404_and_not_a_500() {
        let error = parse_id("not-a-uuid").expect_err("must refuse");
        assert_eq!(error.status(), StatusCode::NOT_FOUND);
    }

    /// The keys a client reads.
    ///
    /// `docs/14`'s rule, and the same reason `venue_routes` pins its own: the
    /// shell renders this response and nothing checks a JSON key against
    /// anything. A renamed `may_trade` is not a compile error anywhere -- it is
    /// a Start button that stays disabled for every verified account.
    #[test]
    fn the_broker_response_pins_the_keys_the_panel_reads() {
        let body = serde_json::to_value(BrokerAccountResponse {
            id: "0f8fad5b-d9cb-469f-a165-70867728950e".into(),
            venue: "binance".into(),
            label: "main".into(),
            status: "verified".into(),
            may_trade: true,
            permissions: json!({"can_trade": true, "can_withdraw": false}),
            deriv_accounts: Vec::new(),
            selected_deriv_account_id: None,
            deriv_environment: None,
            deriv_last_sync_at: None,
            last_verified_at: Some(1),
            last_error: None,
            created_at: 2,
        })
        .expect("serializes");

        assert_eq!(body["venue"], "binance");
        assert_eq!(body["label"], "main");
        assert_eq!(body["status"], "verified");
        assert_eq!(body["may_trade"], true);
        assert_eq!(body["permissions"]["can_withdraw"], false);
        assert_eq!(body["last_verified_at"], 1);
        assert_eq!(body["created_at"], 2);
        // And there is no field a key could be in, whatever a later edit does.
        let rendered = body.to_string();
        assert!(!rendered.contains("ciphertext"), "{rendered}");
        assert!(!rendered.contains("api_secret"), "{rendered}");
    }

    fn deriv_check(real_first: bool) -> AccountCheck {
        let real = trading_engine::deriv::DerivAccountWire {
            account_id: "CR111111".into(),
            currency: Some("USD".into()),
            account_type: Some("real".into()),
            group: Some("row".into()),
            balance: Some(0.0),
            status: Some("active".into()),
        };
        let demo = trading_engine::deriv::DerivAccountWire {
            account_id: "VRTC90001".into(),
            currency: Some("USD".into()),
            account_type: Some("demo".into()),
            group: Some("demo".into()),
            balance: Some(10000.0),
            status: Some("active".into()),
        };
        let deriv_accounts = if real_first { vec![real, demo] } else { vec![demo, real] };
        AccountCheck {
            can_trade: true,
            can_withdraw: false,
            can_deposit: false,
            account_type: Some("virtual".into()),
            permissions: vec!["trade".into()],
            account_id: Some("VRTC90001".into()),
            deriv_accounts,
            maker_commission: None,
            taker_commission: None,
        }
    }

    #[test]
    fn deriv_discovery_identifies_demo_by_metadata_and_defaults_to_it() {
        // Real is first in the REST list; demo must still be chosen by
        // account_type metadata, not list order.
        let permissions = permissions_json(&deriv_check(true), None);
        assert_eq!(permissions["selected_deriv_account_id"], "VRTC90001");
        assert_eq!(permissions["selected_deriv_environment"], "demo");
        assert_eq!(permissions["account_id"], "VRTC90001");
        let accounts = stored_deriv_accounts(&permissions);
        assert_eq!(accounts.len(), 2);
        assert!(!accounts[0].is_demo);
        assert!(accounts[1].is_demo);
        assert_eq!(accounts[1].balance, Some(10000.0));
        assert_eq!(accounts[1].group.as_deref(), Some("demo"));

        let selection = resolve_deriv_selection(&permissions, None).expect("demo selection");
        assert_eq!(selection.account_id, "VRTC90001");
        assert!(selection.is_demo);
        assert_eq!(selection.environment, "demo");
        assert_eq!(selection.currency, "USD");
        assert_eq!(selection.balance, Some(10000.0));
    }

    #[test]
    fn deriv_real_requires_explicit_confirmed_selection_and_never_falls_back() {
        // Only real accounts exist -> nothing is auto-selected and trading is
        // refused; a real account is not silently chosen.
        let mut only_real = deriv_check(true);
        only_real
            .deriv_accounts
            .retain(|a| a.account_type.as_deref() == Some("real"));
        let permissions = permissions_json(&only_real, None);
        assert!(permissions.get("selected_deriv_account_id").is_none());
        let err = resolve_deriv_selection(&permissions, None).expect_err("must refuse");
        assert_eq!(err.code(), "DERIV_ACCOUNT_NOT_SELECTED");

        // A persisted, confirmed real selection is honoured.
        let confirmed = json!({
            "deriv_accounts": permissions["deriv_accounts"],
            "selected_deriv_account_id": "CR111111",
            "selected_deriv_environment": "real",
        });
        let selection = resolve_deriv_selection(&confirmed, None).expect("real selection");
        assert_eq!(selection.account_id, "CR111111");
        assert!(!selection.is_demo);
        assert_eq!(selection.environment, "real");

        // A real selection without the stored real environment is refused.
        let unconfirmed = json!({
            "deriv_accounts": permissions["deriv_accounts"],
            "selected_deriv_account_id": "CR111111",
        });
        let err = resolve_deriv_selection(&unconfirmed, None).expect_err("unconfirmed");
        assert_eq!(err.code(), "DERIV_REAL_CONFIRMATION_REQUIRED");

        // Selecting real while the stored environment is demo is a mismatch.
        let mismatch = json!({
            "deriv_accounts": permissions["deriv_accounts"],
            "selected_deriv_account_id": "CR111111",
            "selected_deriv_environment": "demo",
        });
        let err = resolve_deriv_selection(&mismatch, None).expect_err("mismatch");
        assert_eq!(err.code(), "DERIV_ENVIRONMENT_MISMATCH");
    }

    #[test]
    fn deriv_selection_rejects_invalid_and_inactive_accounts() {
        let permissions = permissions_json(&deriv_check(true), None);
        let err = resolve_deriv_selection(&permissions, Some("CR999999"))
            .expect_err("unknown account");
        assert_eq!(err.code(), "DERIV_ACCOUNT_INVALID");

        let inactive = json!({
            "deriv_accounts": [
                {"account_id": "VRTC90009", "account_type": "demo", "is_demo": true, "status": "inactive"}
            ],
            "selected_deriv_account_id": "VRTC90009",
            "selected_deriv_environment": "demo",
        });
        let err = resolve_deriv_selection(&inactive, None).expect_err("inactive");
        assert_eq!(err.code(), "DERIV_ACCOUNT_INACTIVE");

        // A connection with no discovered list must be re-verified.
        let err = resolve_deriv_selection(&json!({"account_id": "VRTC90001"}), None)
            .expect_err("not discovered");
        assert_eq!(err.code(), "DERIV_ACCOUNTS_NOT_DISCOVERED");
    }

    #[test]
    fn deriv_explicit_selection_and_sync_proof_survive_a_restart() {
        let first = permissions_json(&deriv_check(true), None);
        // Simulate the connect route writing an OTP-verified balance + proof.
        let mut persisted = first.clone();
        persisted["deriv_accounts"][1]["balance"] = json!(12345.67);
        persisted["deriv_last_sync_at"] = json!(1_700_000_000_000_000_000i64);
        persisted["deriv_authenticated_account_id"] = json!("VRTC90001");
        persisted["deriv_authenticated_environment"] = json!("demo");

        // Process restart: the row's JSON is read back and a fresh REST verify
        // runs. The selection and proof for the same account are preserved.
        let round_tripped: Value = serde_json::from_str(&persisted.to_string()).expect("json");
        let after_verify = permissions_json(&deriv_check(true), Some(&round_tripped));
        assert_eq!(after_verify["selected_deriv_account_id"], "VRTC90001");
        assert_eq!(after_verify["selected_deriv_environment"], "demo");
        assert_eq!(after_verify["deriv_last_sync_at"], 1_700_000_000_000_000_000i64);
        assert_eq!(
            after_verify["deriv_authenticated_account_id"],
            "VRTC90001"
        );

        let row = db::broker_accounts::BrokerAccountRow {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            venue: "deriv".into(),
            label: "demo".into(),
            status: "verified".into(),
            permissions: after_verify.clone(),
            last_verified_at: Some(1),
            last_error: None,
            created_at: 1,
            updated_at: 1,
        };
        let view = deriv_accounts_view(&row);
        assert_eq!(view.selected_account_id.as_deref(), Some("VRTC90001"));
        assert_eq!(view.environment.as_deref(), Some("demo"));
        assert!(view.authenticated);
        assert_eq!(view.last_sync_at, Some(1_700_000_000_000_000_000i64));
        let demo = view
            .accounts
            .iter()
            .find(|a| a.account_id == "VRTC90001")
            .expect("demo account");
        assert!(demo.is_demo);
        assert_eq!(demo.balance, Some(12345.67));
        assert!(demo.selected);
        // No credential, OTP, or websocket URL is in the client view.
        let rendered = serde_json::to_string(&view).expect("json");
        assert!(!rendered.contains("wss://"), "{rendered}");
        assert!(!rendered.contains("otp="), "{rendered}");

        // Switching selection invalidates the old proof and requires fresh OTP.
        let mut switched = after_verify.clone();
        switched["selected_deriv_account_id"] = json!("CR111111");
        switched["selected_deriv_environment"] = json!("real");
        let switched_permissions = permissions_json(&deriv_check(true), Some(&switched));
        // Proof was for the demo account, so it is dropped on a real selection.
        assert!(switched_permissions
            .get("deriv_authenticated_account_id")
            .is_none());
        assert!(switched_permissions.get("deriv_last_sync_at").is_none());
    }

    #[test]
    fn deriv_refresh_never_silently_switches_a_selected_demo_to_real() {
        let existing = json!({
            "deriv_accounts": [
                {"account_id": "CR111111", "account_type": "real", "is_demo": false, "status": "active"},
                {"account_id": "VRTC90001", "account_type": "demo", "is_demo": true, "status": "active"}
            ],
            "selected_deriv_account_id": "VRTC90001",
            "selected_deriv_environment": "demo",
        });
        // Even if the venue reorders the list (real first) and adds accounts,
        // the explicit selection stays on demo.
        let mut check = deriv_check(true);
        check.deriv_accounts.reverse();
        let refreshed = permissions_json(&check, Some(&existing));
        assert_eq!(refreshed["selected_deriv_account_id"], "VRTC90001");
        assert_eq!(refreshed["selected_deriv_environment"], "demo");

        // A selection that disappeared from the venue list is replaced by a
        // demo account, never by a real one.
        let gone = json!({
            "selected_deriv_account_id": "VRTC000000",
            "selected_deriv_environment": "demo",
        });
        let refreshed = permissions_json(&deriv_check(true), Some(&gone));
        assert_eq!(refreshed["selected_deriv_account_id"], "VRTC90001");
        assert_eq!(refreshed["selected_deriv_environment"], "demo");
    }

    #[test]
    fn the_available_response_pins_the_keys_the_picker_reads() {
        let body = serde_json::to_value(AvailableBrokerResponse {
            venue: "binance".into(),
            name: "Binance".into(),
            keys_url: "https://example.invalid/keys".into(),
            guidance: "trading only".into(),
            requires_venue_opt_in: true,
            referral_url: None,
        })
        .expect("serializes");

        assert_eq!(body["venue"], "binance");
        assert_eq!(body["name"], "Binance");
        assert_eq!(body["keys_url"], "https://example.invalid/keys");
        assert_eq!(body["requires_venue_opt_in"], true);
    }

    #[test]
    fn the_disconnect_response_pins_the_keys_the_panel_reads() {
        let body = serde_json::to_value(DisconnectResponse {
            id: "0f8fad5b-d9cb-469f-a165-70867728950e".into(),
            bots_killed: vec!["8f3a".into()],
        })
        .expect("serializes");

        assert_eq!(body["id"], "0f8fad5b-d9cb-469f-a165-70867728950e");
        assert_eq!(body["bots_killed"].as_array().map(Vec::len), Some(1));
    }
}
