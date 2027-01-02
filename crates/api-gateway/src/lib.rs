//! # `api-gateway`
//!
//! The single REST + WebSocket surface the frontend talks to
//! (`docs/12-API-GATEWAY.md`).
//!
//! ## Why this is a library with a thin binary
//!
//! Everything that decides anything lives here, and `main.rs` only reads the
//! environment, wires the state and serves. The reason is testability: an
//! integration test in `tests/` cannot reach into a binary crate, so while this
//! was all `main.rs` the only way to check a route was to start a server and
//! curl it. Now `tests/` can build the same router the binary serves.
//!
//! ## Every capability is optional at startup
//!
//! A deployment with no Bedrock credentials still serves `/healthz` and
//! `/candles`; only `/agent/*` answers 503. The same is true of the database
//! and of `JWT_SECRET`. "Up but degraded" beats crash-looping because one
//! environment variable is missing -- and each degraded capability says which
//! variable is missing rather than failing anonymously.
//!
//! ## What is public
//!
//! `docs/12` says to decide explicitly rather than default to open. The
//! decision: **`/auth/*`, `/healthz`, `/readyz` and the market-data reads are
//! public; everything that touches someone's strategies, bots or skills
//! requires a bearer token.** Anonymous chart viewing is allowed because the
//! page is a chart and market data is not user data.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use serde::Serialize;
use tracing::warn;

use ai_agent::{Agent, SkillLibrary};
use db::Database;
use observability::metrics::Registry;
use observability::QueueSink;

use crate::auth::AuthConfig;

pub mod agent_routes;
pub mod analytics_routes;
pub mod auth;
pub mod auth_routes;
pub mod auto_thesis;
pub mod billing;
pub mod bot_routes;
pub mod bots;
pub mod broker_routes;
pub mod capabilities;
pub mod captures;
pub mod chart_routes;
pub mod chat_routes;
pub mod community_routes;
pub mod composition_codegen;
pub mod symbol_room_routes;
pub mod concept_routes;
pub mod discipline_guard;
pub mod documents;
pub mod dom;
pub mod drawing_routes;
pub mod econ_routes;
pub mod error;
pub mod event_engine;
pub mod extract;
pub mod footprint_routes;
pub mod indicator_alerts;
pub mod indicator_heatmap;
pub mod indicator_preview;
pub mod indicator_workspace_routes;
pub mod kronos_routes;
pub mod market_data;
pub mod market_network_routes;
pub mod market_routes;
pub mod markov_routes;
pub mod metrics;
pub mod multiscale_routes;
pub mod orderflow_routes;
pub mod parameter_sweep;
pub mod platform_algo_lab;
pub mod platform_algo_llm;
pub mod platform_algo_routes;
mod platform_neural;
pub mod pine_cheatsheet;
pub mod pine_codegen;
pub mod pine_preview_runner;
pub mod plot;
pub mod provider_routes;
pub mod rate_limit;
pub mod trade_routes;
pub mod watch_routes;
pub mod watcher;
pub mod workspace_routes;
// docs/38 Phase A: the host's BacktestRunner for the agent — backtests over
// the window service, skills resolved to reference strategies.
pub mod research;
pub mod scan_routes;
// docs/23 Phase 9: Pine-lite script vetting. No persistence here -- scripts
// live in the indicator-workspace revision tables as a new representation.
pub mod script_routes;
// The deployment's SearXNG instance, as the agent's `search_web` backend.
pub mod searxng;
pub mod skills_routes;
pub mod strategy_routes;
pub mod tickers;
pub mod venue_routes;
pub mod ws;

/// Shared application state handed to every route handler.
#[derive(Clone)]
pub struct AppState {
    /// The economic event engine's store.
    pub econ: econ_routes::EconStore,
    /// Database handle. `None` when running without a database configured.
    pub db: Option<Arc<Database>>,
    /// Subscriptions, entitlements and usage metering (`docs/52`).
    ///
    /// `None` when there is no database: a deployment that cannot store a
    /// subscription says so at `/billing/*`. Gated routes then fall back to
    /// Free behavior rather than granting a paid capability -- there is no
    /// store to meter or record one in.
    pub billing: Option<Arc<billing::BillingService>>,
    /// The agent. `None` when Bedrock is not configured.
    pub agent: Option<Arc<Agent>>,
    /// Skill library, loaded from disk at startup.
    pub skills: Arc<SkillLibrary>,
    /// Session signing. `None` when `JWT_SECRET` is unset, in which case
    /// `/auth/*` answers 503 rather than pretending to authenticate.
    pub auth: Option<Arc<AuthConfig>>,
    /// Owns the running bots and the market feed they share.
    pub bots: Arc<bots::BotSupervisor>,
    /// Derived market events (sweeps, structure breaks, gaps), produced by the
    /// feed watchers and read by the shell and the agent.
    ///
    /// Shared at the top level so the REST and socket routes read the *same*
    /// lanes the watchers write, exactly as `bots` is shared for the raw lanes.
    pub events: Arc<event_engine::EventEngine>,
    /// On-demand chart captures the shell uploads and runs collect
    /// (`docs/48`). Shared so the upload route and the socket's run builder
    /// rendezvous on the same buffer.
    pub captures: captures::CaptureBuffer,
    /// REST client for the history the in-memory buffer does not cover.
    ///
    /// Chart history is **not** persisted -- the database is a free tier with
    /// 6 GB for every symbol of every market -- so a window older than the
    /// buffer is fetched from the venue, here, and then dropped. Always
    /// present: it is a `reqwest` client and a base URL, not a connection.
    // `::market_data` rather than `market_data`: this crate has its own
    // `market_data` module (the agent's Postgres-backed source), and without the
    // leading `::` the name resolves to that instead of the crate.
    pub backfill: ::market_data::BackfillClient,
    /// The one place a candle window is assembled, for every consumer.
    ///
    /// The chart route and the agent both read through this, over the same
    /// `HistoryRegistry` the bots' feed fills. It exists so the two **cannot
    /// disagree** about what a bar was -- which they did while the chart merged
    /// RAM with the venue and the agent read Postgres, so a symbol the agent
    /// had no rows for answered "no data" at the same moment its chart drew
    /// perfectly well.
    pub windows: ::market_data::WindowService,
    /// What the venue actually offers, for search and validation.
    ///
    /// `MARKET_SYMBOLS` is this deployment's *watchlist* -- what to keep warm --
    /// and it was being used as the limit of what the platform would admit
    /// exists. That is why a chart that could draw any Binance symbol refused
    /// one nobody had listed, and why the error named a variable the user has
    /// never heard of. The authority is the venue's `exchangeInfo`, fetched once
    /// and cached in RAM; the watchlist stays a *warm-start hint*.
    // `::market_data` for the same reason as `backfill` above: this crate has
    // its own `market_data` module and a bare name would resolve to it.
    pub symbols: ::market_data::SymbolIndex,
    /// Additional symbols included in the default market scan universe.
    ///
    /// Loaded once from `MARKET_SCAN_SYMBOLS`; separate from `MARKET_SYMBOLS`,
    /// which only controls which live feeds are kept warm.
    pub market_scan_symbols: Vec<String>,
    /// The capability registry: what each provider can honestly supply, joined
    /// against the analytical catalog (`docs/38`).
    ///
    /// Assembled once at boot from `capabilities::descriptor::STANDARD` and
    /// `market_data`'s provider profiles, and immutable afterwards. The
    /// deployment report's analysis view reads it; Phase 1's tool provenance
    /// and the agent's prompt summary will read the same instance, so there is
    /// one answer to "can this symbol support this analysis" rather than one
    /// per consumer.
    pub capability_registry: Arc<::capabilities::Registry>,
    /// The agent's backtest runner (`docs/38`, Phase A).
    ///
    /// Held in state rather than built per request: it is a cheap handle over
    /// the window service, and one construction site means every agent entry
    /// point — REST and WebSocket — attaches the same runner.
    pub research: Arc<research::WindowBacktestRunner>,
    /// The deployment's SearXNG instance, as the agent's `search_web` backend.
    ///
    /// `None` when `SEARXNG_BASE_URL` is unset -- the tool then reports web
    /// search as unconfigured, exactly like the other optional capabilities.
    /// Held in state so every agent entry point (REST, WebSocket, the watcher)
    /// attaches the same client.
    pub web_search: Option<Arc<searxng::SearxngSearcher>>,
    /// Per-user limits on the endpoints that cost money (`docs/12`).
    pub agent_limits: Arc<rate_limit::RateLimiter>,
    /// The metric registry every handler records into, served at `/metrics`.
    ///
    /// Held in the state rather than reached for through a global so a test can
    /// assert on its own numbers instead of whatever the last test left behind.
    pub metrics: Arc<Registry>,
    /// Where raised alerts are queued for delivery to an external webhook, if
    /// one is configured. `None` means the log and the audit trail only.
    pub alert_queue: Option<Arc<QueueSink>>,
    /// Where the live Binance client points.
    ///
    /// Read from `BINANCE_BASE_URL` once at startup, rather than per request.
    /// A process-wide environment lookup inside a handler is a hidden global:
    /// it made the venue's address something a test could only redirect by
    /// mutating the process environment, which this repository's own tests
    /// spell out as unsafe to do while anything else is reading it. As a field
    /// it is config, and a mock venue can stand in for the real one.
    pub binance_base_url: String,
    /// Venue 24-hour statistics for the watchlist, behind a short cache.
    ///
    /// Shared through the state rather than built per request for the same
    /// reason the rate limiter is: the cache is the feature. A per-call cache
    /// would turn every connected watchlist into its own venue poller, which
    /// is the load this exists to absorb. Behind an `Arc` because
    /// [`AppState`] is `Clone` per request and the cache is shared mutable
    /// state -- a clone of it would be a second cache, i.e. no cache.
    pub tickers: Arc<tickers::TickerCache>,
    /// Seals and opens users' own exchange credentials (`docs/15`).
    ///
    /// `None` when `BROKER_KEK` is unset, in which case `/brokers` answers 503
    /// rather than pretending to store anything. That is the same "up but
    /// degraded" rule as the database and the agent: a deployment without the
    /// variable still serves charts, and the routes that cannot work say why
    /// instead of failing anonymously.
    ///
    /// The vault is the *only* thing in this process that can turn stored
    /// ciphertext back into a key, which is why it is held here rather than
    /// reached for through a global.
    pub vault: Option<Arc<trading_engine::SecretVault>>,
    /// The sandbox every bot's decisions run inside.
    ///
    /// `Phase 6` said "first simulated, later with real orders -- always through
    /// the same strategy-runtime/sandbox path the backtester uses". The
    /// backtester never used the sandbox, and trading-engine never called it
    /// either. This field is what makes that claim true: `POST /bots` builds
    /// both paper and live bots through [`PaperBot::sandboxed`] and
    /// [`LiveBot::sandboxed`] rather than through the native constructors.
    pub sandbox: Arc<sandbox::Sandbox>,
    /// Dedicated executor for server-side Pine-Lite preview scripts.
    pub pine_preview: Arc<dyn pine_preview_runner::PinePreviewExecutor>,
    /// Bounds concurrent generated-script previews sharing the gateway host.
    pub pine_preview_slots: Arc<tokio::sync::Semaphore>,
    /// Platform algo bot operator credentials and single-flight run lock.
    pub platform_algo: Arc<platform_algo_routes::PlatformAlgoRuntime>,
}

/// The audit event type an alert is written under.
///
/// Its own type rather than a flavour of `bot.notification`: an alert is raised
/// by the platform about the platform, and an engineer filtering the trail for
/// "what did the system say about itself" should not have to read bot rows.
pub const ALERT_EVENT: &str = "platform.alert";

/// Now, in unix nanoseconds — the platform's one clock.
///
/// Nanoseconds because that is what the schema stores (`docs/13`), and one
/// helper because there were three byte-identical private copies of this in
/// `bots`, `bot_routes` and `strategy_routes`. Three copies of a clock is three
/// chances for one of them to be edited into milliseconds, and the failure that
/// causes is a timestamp two thousand years out rather than a compile error.
#[must_use]
pub(crate) fn now_ns() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as i64)
}

/// Health response body.
#[derive(Serialize)]
pub struct HealthResponse {
    /// Always "ok" when the process is alive.
    pub status: &'static str,
    /// Whether the database answered a live probe.
    pub database: &'static str,
}

/// Where skill documents are read from.
///
/// An environment override rather than a hardcoded `./skills`, so the deployed
/// container can point at a mounted volume.
pub const SKILLS_DIR_ENV: &str = "SKILLS_DIR";

/// Where the workstation is served from.
///
/// `docs/14`'s decision put the chart engine in `frontend/app` beside a
/// vanilla-JS shell, so that directory is the application.
pub const FRONTEND_DIR_ENV: &str = "FRONTEND_DIR";

/// Where the Phase 5 stopgap page lives.
///
/// Kept reachable at `/mvp` rather than deleted: it is a working chart, it is
/// referenced by `docs/02`, and having two ways to look at the same API is
/// useful while the workstation is new.
const MVP_DIR: &str = "frontend/mvp";

/// Build the router.
///
/// A function rather than an inline chain in `main` so tests can construct the
/// exact router that ships, instead of a copy of it that drifts.
pub fn router(state: AppState) -> Router {
    // Cloned before the state is moved into the router: the middleware has to
    // be built with its own copy, and layers are applied before `with_state`.
    let registry = Arc::clone(&state.metrics);

    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/capabilities", get(capability_report))
        .route("/broker-capabilities", get(broker_capability_catalog))
        .route("/trade/contracts", get(trade_routes::contracts))
        .route("/trade/order", post(trade_routes::order))
        .route("/trade/portfolio", get(trade_routes::portfolio))
        .route("/trade/sell", post(trade_routes::sell))
        .route("/concepts", get(concept_routes::concepts))
        .route("/concept-events", get(concept_routes::concept_events))
        .route("/concept-events/scan", get(concept_routes::scan))
        .route("/alchemist/scan", get(concept_routes::alchemist_scan))
        .route("/apa/scan", get(concept_routes::apa_scan))
        .route("/flipping-markets/scan", get(concept_routes::flipping_markets_scan))
        .route("/econ/latest", get(econ_routes::latest))
        .route("/econ/next", get(econ_routes::next))
        .route(
            "/econ/forecast",
            axum::routing::post(econ_routes::forecast_override),
        )
        .route("/econ/reaction", get(econ_routes::reaction))
        .route("/econ/macro", get(econ_routes::macro_context))
        .route("/news/latest", get(econ_routes::news_latest))
        .route("/news/sentiment", get(econ_routes::news_sentiment))
        .route("/indicator-series", get(concept_routes::indicator_series))
        .route("/indicator-heatmap", get(indicator_heatmap::get))
        .route("/market-network", get(market_network_routes::get))
        .route("/causal-network", get(market_network_routes::get_causal))
        .route("/quote-profile", get(concept_routes::quote_profile))
        .route("/concept-events/smt", get(concept_routes::smt))
        .route("/compositions/backtest", post(concept_routes::backtest))
        .route("/compositions/generate", post(concept_routes::generate))
        // Prometheus scrapes this. Public, like the health endpoints: it names
        // no user and no strategy, only counts.
        .route("/metrics", get(metrics::scrape))
        .route("/auth/register", post(auth_routes::register))
        .route("/auth/login", post(auth_routes::login))
        .route("/auth/me", get(auth_routes::me))
        // Subscriptions (`docs/52`). The catalog is public so a pricing page
        // can render before sign-in; everything about a subscription is
        // owner-scoped, and the webhook is authenticated by its HMAC signature
        // rather than by a session.
        .route("/billing/plans", get(billing::plans_route))
        .route("/billing/subscription", get(billing::entitlements))
        .route("/billing/usage", get(billing::usage))
        .route("/billing/subscribe", post(billing::subscribe))
        .route("/billing/cancel", post(billing::cancel))
        .route("/billing/resume", post(billing::resume))
        .route("/billing/webhook", post(billing::webhook))
        // Community indicators (`docs/53`). Browsing starts at Core and
        // publishing at Elite; both gates live in the handlers.
        .route(
            "/community/indicators",
            get(community_routes::list).post(community_routes::publish),
        )
        .route(
            "/community/indicators/installed",
            get(community_routes::installed),
        )
        .route("/community/indicators/mine", get(community_routes::mine))
        .route(
            "/community/indicators/{slug}",
            get(community_routes::get).patch(community_routes::patch),
        )
        .route(
            "/community/indicators/{slug}/versions",
            post(community_routes::add_version),
        )
        .route(
            "/community/indicators/{slug}/install",
            post(community_routes::install),
        )
        .route(
            "/community/indicators/{slug}/update",
            post(community_routes::update),
        )
                .route("/community/indicators/{slug}/report",
            post(community_routes::report),
        )
        .route("/symbol-rooms/{symbol}/join", post(symbol_room_routes::join))
        .route("/symbol-rooms/{symbol}/leave", post(symbol_room_routes::leave))
        .route("/symbol-rooms/{symbol}/advocates", get(symbol_room_routes::advocates))
        .route(
            "/symbol-rooms/{symbol}/broadcast",
            // Room messages may carry a shared chart image (base64 data URL,
            // max 2 MB decoded); the default 2 MB JSON body cap is too tight.
            post(symbol_room_routes::broadcast)
                .layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route("/symbol-rooms/{symbol}/messages", get(symbol_room_routes::history))
        .route("/ws/symbol-room/{symbol}", get(symbol_room_routes::stream))
        .route("/candles", get(market_routes::candles))
        .route("/script-candles", get(market_routes::script_pool_candles))
        .route(
            "/markov/evidence/{id}/settle",
            post(markov_routes::settle_evidence),
        )
        .route("/symbols", get(market_routes::symbols))
        // Both literal paths must be registered before any `/symbols/{symbol}`
        // wildcard, or they would be read as a symbol named "search".
        .route("/symbols/search", get(market_routes::search_symbols))
        .route("/symbols/validate", get(market_routes::validate_symbol))
        .route("/tickers", get(tickers::tickers))
        // The question that comes *before* a chart: which symbol. One route,
        // because a scan is one measurement over many instruments -- see the
        // module doc for why it is not a `/candles` parameter.
        .route("/scan", get(scan_routes::scan))
        .route("/kronos/forecast", get(kronos_routes::forecast))
        .route("/scan/multiscale", get(multiscale_routes::scan_multiscale))
        .route("/platform/algo/analyze", get(platform_algo_routes::analyze))
        .route("/platform/algo/run-once", post(platform_algo_routes::run_once))
        .route("/platform/algo/status", get(platform_algo_routes::status))
        .route("/platform/algo/whoami", get(platform_algo_routes::whoami))
        .route(
            "/platform/algo/performance",
            get(platform_algo_routes::performance),
        )
        .route(
            "/platform/algo/active-bot",
            post(platform_algo_routes::set_active_bot),
        )
        .route("/platform/algo/summary", get(platform_algo_routes::summary))
        .route("/platform/algo/replay", post(platform_algo_routes::replay))
        .route("/platform/algo/backtest/by-symbol", post(platform_algo_routes::jobs::backtest))
        .route("/platform/algo/backtest/portfolio", post(platform_algo_routes::jobs::portfolio_backtest))
        .route("/platform/algo/train", post(platform_algo_routes::jobs::train))
        .route("/platform/algo/models", get(platform_algo_routes::jobs::models))
        .route("/platform/algo/jobs/{id}", get(platform_algo_routes::jobs::status))
        .route("/platform/algo/jobs/{id}/cancel", post(platform_algo_routes::jobs::cancel))
        .route("/platform/algo/backtest", post(platform_algo_routes::backtest))
        .route("/platform/algo/backtest/search", post(platform_algo_routes::backtest_search))
        .route(
            "/platform/algo/backtest/search/{job_id}",
            get(platform_algo_routes::backtest_search_status),
        )
        .route(
            "/platform/algo/backtest/search/{job_id}/cancel",
            post(platform_algo_routes::backtest_search_cancel),
        )
        .route("/platform/algo/backtest/apply", post(platform_algo_routes::backtest_apply))
        .route("/platform/algo/lab/run", post(platform_algo_lab::run_lab))
        .route("/platform/algo/lab/slaves", get(platform_algo_lab::list_slaves))
        .route(
            "/platform/algo/lab/slaves/{id}/promote",
            post(platform_algo_lab::promote_slave),
        )
        .route(
            "/platform/algo/lab/slaves/{id}/retire",
            post(platform_algo_lab::retire_slave),
        )
        .route("/platform/algo/live/status", get(platform_algo_routes::live_status))
        .route("/platform/algo/live/shadow-report", get(platform_algo_routes::live_shadow_report))
        .route("/platform/algo/live/arm", post(platform_algo_routes::live_arm))
        .route("/platform/algo/live/disarm", post(platform_algo_routes::live_disarm))
        .route("/platform/algo/live/reconcile", post(platform_algo_routes::live_reconcile))
        .route("/platform/algo/live/account-snapshot", post(platform_algo_routes::live_account_snapshot))
        .route("/platform/algo/bot/update", post(platform_algo_routes::update_bot))
        .route(
            "/platform/algo/config",
            get(platform_algo_routes::get_config).put(platform_algo_routes::update_config),
        )
        .route(
            "/platform/algo/deriv/accounts",
            get(platform_algo_routes::get_deriv_accounts),
        )
        .route(
            "/platform/algo/deriv/symbols",
            get(platform_algo_routes::get_deriv_symbols),
        )
        .route(
            "/platform/algo/edge-research",
            post(platform_algo_routes::edge_research),
        )
        .route(
            "/platform/algo/deriv/close",
            post(platform_algo_routes::deriv_close_contract),
        )
        .route("/platform/algo/runs", get(platform_algo_routes::runs))
        .route(
            "/platform/algo/decisions",
            get(platform_algo_routes::decisions),
        )
        .route("/platform/algo/orders", get(platform_algo_routes::orders))
        .route(
            "/platform/algo/positions",
            get(platform_algo_routes::positions),
        )
        .route(
            "/platform/algo/slaves/health",
            get(platform_algo_routes::slaves_health),
        )
        .route(
            "/platform/algo/kill-switch",
            post(platform_algo_routes::kill_switch),
        )
        .route("/platform/algo/pause", post(platform_algo_routes::pause))
        .route("/platform/algo/resume", post(platform_algo_routes::resume))
        .route(
            "/auto-setups",
            get(auto_thesis::list_auto_setups).post(auto_thesis::refresh_auto_setups),
        )
        .route("/footprint", get(footprint_routes::footprint))
        .route("/footprint/coverage", get(footprint_routes::coverage))
        .route("/bar-delta-stats", get(orderflow_routes::bar_delta_stats))
        .route("/delta-by-size", get(orderflow_routes::delta_by_size))
        .route("/profile-memory", get(orderflow_routes::profile_memory))
        .route("/icebergs", get(orderflow_routes::icebergs))
        .route("/vpin", get(orderflow_routes::vpin))
        .route("/orderbook", get(market_routes::orderbook))
        .route(
            "/strategies",
            get(strategy_routes::list).post(strategy_routes::create),
        )
        // Both before `/strategies/{id}`, or the literal paths would be read as
        // an id.
        .route("/strategies/validate", post(strategy_routes::validate))
        // docs/23: the Pine-lite vet gate. A script that never passed here
        // has no path to a chart or a bot.
        .route("/scripts/vet", post(script_routes::vet))
        .route("/scripts/capabilities", get(script_routes::capabilities))
        .route("/strategies/reference", get(strategy_routes::reference))
        .route("/strategies/examples", get(strategy_routes::examples))
        .route("/strategies/schema", get(strategy_routes::schema))
        .route(
            "/strategies/{id}",
            get(strategy_routes::get)
                .put(strategy_routes::update)
                .delete(strategy_routes::remove),
        )
        .route(
            "/strategies/{id}/validate",
            post(strategy_routes::validate_stored),
        )
        .route("/strategies/{id}/backtest", post(strategy_routes::backtest))
        .route(
            "/strategies/{id}/sweep",
            post(strategy_routes::parameter_sweep),
        )
        .route(
            "/strategies/{id}/search",
            post(strategy_routes::goal_search),
        )
        .route(
            "/indicator-workspaces/{id}/promote",
            post(indicator_workspace_routes::promote_revision),
        )
        .route(
            "/strategies/{id}/backtests",
            get(strategy_routes::list_backtests),
        )
        .route("/backtests/{id}", get(strategy_routes::get_backtest))
        .route(
            "/indicator-workspaces",
            get(indicator_workspace_routes::list).post(indicator_workspace_routes::create),
        )
        .route(
            "/indicator-workspaces/{id}",
            get(indicator_workspace_routes::get).delete(indicator_workspace_routes::delete),
        )
        .route(
            "/indicator-workspaces/{id}/revisions",
            get(indicator_workspace_routes::revisions)
                .post(indicator_workspace_routes::create_revision),
        )
        .route(
            "/indicator-workspaces/{id}/concept-compositions",
            post(indicator_workspace_routes::create_concept_composition),
        )
        .route(
            "/indicator-workspaces/{id}/scripts",
            post(indicator_workspace_routes::submit_script),
        )
        .route(
            "/indicator-workspaces/{id}/revisions/{revision_id}",
            get(indicator_workspace_routes::get_revision),
        )
        .route(
            "/indicator-workspaces/{id}/revisions/{revision_id}/restore",
            post(indicator_workspace_routes::restore_revision),
        )
        .route(
            "/indicator-workspaces/{id}/revisions/{revision_id}/review",
            post(indicator_workspace_routes::review_revision),
        )
        .route(
            "/indicator-workspaces/{id}/messages",
            get(indicator_workspace_routes::messages)
                .post(indicator_workspace_routes::create_message),
        )
        .route(
            "/indicator-workspaces/{id}/messages/stream",
            post(indicator_workspace_routes::create_message_stream),
        )
        .route(
            "/indicator-workspaces/{id}/alerts",
            get(indicator_workspace_routes::list_alerts).put(indicator_workspace_routes::set_alert),
        )
        .route(
            "/indicator-workspaces/{id}/preferences",
            post(indicator_workspace_routes::record_preference),
        )
        .route(
            "/indicator-workspaces/{id}/bot-drafts",
            get(indicator_workspace_routes::list_bot_drafts)
                .post(indicator_workspace_routes::create_bot_draft),
        )
        .route(
            "/indicator-workspaces/{id}/bot-drafts/{draft_id}/approve",
            post(indicator_workspace_routes::approve_bot_draft),
        )
        .route("/discipline-guard/status", get(discipline_guard::get_status))
        .route("/discipline-guard/config", put(discipline_guard::put_config))
        .route("/discipline-guard/events", get(discipline_guard::get_events))
        .route("/bots", get(bot_routes::list).post(bot_routes::create))
        .route(
            "/bots/{id}",
            get(bot_routes::get).delete(bot_routes::delete),
        )
        .route("/bots/{id}/pause", post(bot_routes::pause))
        .route("/bots/{id}/resume", post(bot_routes::resume))
        .route("/bots/{id}/kill", post(bot_routes::kill))
        .route("/bots/{id}/notifications", get(bot_routes::notifications))
        // A user's own broker accounts (`docs/15`). Behind a token like every
        // other owner-scoped resource, and the only paths that ever handle a
        // plaintext API key -- for the milliseconds between the request body
        // and the seal.
        //
        // `/brokers/available` is registered before `/brokers/{id}`, or the
        // literal path would be read as an account id.
        .route(
            "/brokers",
            get(broker_routes::list).post(broker_routes::connect),
        )
        .route("/brokers/available", get(broker_routes::available))
        // Deriv account discovery / explicit selection / OTP-authenticated
        // connect. Registered before `/brokers/{id}` so the literal paths are
        // never read as a broker row id.
        .route(
            "/brokers/deriv/accounts",
            get(broker_routes::list_deriv_accounts),
        )
        .route(
            "/brokers/deriv/accounts/active",
            get(broker_routes::active_deriv_account),
        )
        .route(
            "/brokers/deriv/accounts/select",
            post(broker_routes::select_deriv_account),
        )
        .route(
            "/brokers/deriv/accounts/connect",
            post(broker_routes::connect_deriv_account),
        )
        .route(
            "/brokers/{id}",
            get(broker_routes::get).delete(broker_routes::disconnect),
        )
        .route("/brokers/{id}/verify", post(broker_routes::verify))
        .route("/venues", get(venue_routes::list))
        .route("/venues/{venue}/opt-in", post(venue_routes::opt_in))
        .route("/venues/{venue}/revoke", post(venue_routes::revoke))
        // The chart's drawing layer (`docs/14`). Owner-scoped like everything
        // else that belongs to somebody: a drawing is the user's own analysis of
        // a symbol, so it is behind a bearer token while the market data under it
        // is not.
        .route(
            "/drawings",
            get(drawing_routes::list).post(drawing_routes::create),
        )
        .route(
            "/drawings/{id}",
            put(drawing_routes::update).delete(drawing_routes::remove),
        )
        // The workspace, kept (`docs/45`): sessions are the multi-panel grid,
        // named; templates are sessions nobody trades from until restored.
        .route(
            "/chart-sessions",
            get(chart_routes::list_sessions).post(chart_routes::create_session),
        )
        .route(
            "/chart-sessions/{id}",
            get(chart_routes::get_session)
                .put(chart_routes::update_session)
                .delete(chart_routes::delete_session),
        )
        .route(
            "/chart-sessions/{id}/restore",
            post(chart_routes::restore_session),
        )
        // The whole shell workspace, as one opaque snapshot (`docs/54`). A
        // pane is a view, not a saved layout: it takes no plan slot, and
        // restoring it is one read rather than N chart-session reads.
        .route(
            "/workspace",
            get(workspace_routes::get).put(workspace_routes::put),
        )
        // Point-in-time captures. The agent's take_snapshot tool and this
        // route write the same table; `created_by` says which door.
        .route(
            "/chart-snapshots",
            get(chart_routes::list_snapshots).post(chart_routes::capture_snapshot),
        )
        .route("/chart-snapshots/{id}", get(chart_routes::get_snapshot))
        // The kept detections. Explicit saves only -- the route validates the
        // detector's vocabulary and levels at the door.
        .route(
            "/pattern-library",
            get(chart_routes::list_library).post(chart_routes::save_pattern),
        )
        .route(
            "/pattern-library/{id}",
            delete(chart_routes::delete_saved_pattern),
        )
        // The agent panel's conversation history: what used to live in one
        // browser array now survives a reload and follows the user. Turns are
        // saved as they finish; owner-scoped like everything of somebody's.
        .route("/chats", get(chat_routes::list).post(chat_routes::create))
        .route(
            "/chats/{id}",
            get(chat_routes::get).delete(chat_routes::remove),
        )
        .route("/chats/{id}/turns", post(chat_routes::append))
        // Patterns over many symbols, on demand. Public like `/scan`: candles
        // are market data, and nothing about the answer is the caller's own.
        .route("/scan/patterns", post(chart_routes::scan_patterns))
        .route("/events", get(event_engine::events))
        .route("/ws/events/{symbol}", get(event_engine::stream))
        .route("/agent/ask", post(agent_routes::ask))
        .route(
            "/agent/generate-image",
            post(agent_routes::generate_image)
                .layer(axum::extract::DefaultBodyLimit::max(18 * 1024 * 1024)),
        )
        .route("/agent/captures", post(agent_routes::upload_capture))
        .route(
            "/watch-monitors",
            get(watch_routes::list_monitors).post(watch_routes::create_monitor),
        )
        .route(
            "/watch-monitors/{id}",
            axum::routing::patch(watch_routes::patch_monitor).delete(watch_routes::delete_monitor),
        )
        .route("/watch-events", get(watch_routes::list_events))
        .route(
            "/analytics/predictions",
            get(analytics_routes::list_predictions).post(analytics_routes::record_prediction),
        )
        .route(
            "/analytics/predictions/settle",
            post(analytics_routes::settle_predictions),
        )
        .route("/analytics/drift", get(analytics_routes::drift_report))
        .route(
            "/analytics/opportunities",
            get(analytics_routes::list_opportunities).post(analytics_routes::record_opportunity),
        )
        .route(
            "/analytics/opportunities/settle",
            post(analytics_routes::settle_opportunity),
        )
        .route(
            "/agent/generate-strategy",
            post(agent_routes::generate_strategy),
        )
        .route(
            "/agent/provider-config",
            get(provider_routes::get)
                .put(provider_routes::put)
                .delete(provider_routes::delete),
        )
        .route(
            "/skills",
            get(skills_routes::list).post(skills_routes::create),
        )
        .route(
            "/skills/{id}",
            get(skills_routes::get)
                .put(skills_routes::create_version)
                .delete(skills_routes::remove),
        )
        // WebSocket channels (`docs/12`). Registered alongside the REST
        // routes because they share the state and the auth story.
        .route("/ws/market/{symbol}/{timeframe}", get(ws::market))
        .route("/ws/orderbook/{*symbol}", get(ws::orderbook))
        .route("/ws/ticks/{*symbol}", get(ws::provider_ticks))
        .route("/ws/quotes/{*symbol}", get(ws::provider_quotes))
        .route("/ws/agent/{session_id}", get(ws::agent))
        .route("/ws/bots/{bot_id}", get(ws::bot))
        // Served from the same origin as the API, so the page needs no CORS
        // policy and no second process.
        //
        // Explicit routes rather than a static-file service: the shell is a
        // handful of named files (`tests/packaging.rs` checks that every one the
        // page asks for is here), and naming them means an unknown path is a
        // JSON 404 from the API rather than an HTML one from a directory
        // listing.
        .route("/", get(app_index))
        .route("/symbol-chat", get(symbol_chat_page))
        .route("/news", get(news_page))
        .route("/discipline-guard", get(discipline_guard_page))
        .route("/platform-admin", get(platform_admin_page))
        .route("/app.js", get(app_js))
        .route("/builder.js", get(builder_js))
        .route("/assets/{*path}", get(asset))
        .route("/chart_engine.wasm", get(chart_wasm))
        .route("/mvp", get(index))
        .layer(axum::middleware::from_fn_with_state(
            registry,
            metrics::track,
        ))
        .with_state(state)
}

/// Where the workstation's files live.
fn frontend_dir() -> String {
    std::env::var(FRONTEND_DIR_ENV).unwrap_or_else(|_| "frontend/app".into())
}

/// Content type for one of the four asset kinds the shell loads.
///
/// An allowlist rather than a guess: `read_frontend` will read any name it is
/// given, and this is the one route that takes a path from the URL.
fn asset_content_type(path: &str) -> Option<&'static str> {
    match path.rsplit('.').next()?.to_ascii_lowercase().as_str() {
        "css" => Some("text/css; charset=utf-8"),
        "js" => Some("text/javascript; charset=utf-8"),
        "woff2" => Some("font/woff2"),
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Whether a decoded asset path is a plain relative path.
///
/// Rejects empty segments, `.`/`..`, dotfiles and backslashes. The `Path`
/// extractor has already percent-decoded, so `%2e%2e` arrives here as `..`
/// and is refused by the same rule as a literal one.
fn valid_asset_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 200
        && !path.contains('\\')
        && path.split('/').all(|segment| {
            !segment.is_empty() && segment != "." && segment != ".." && !segment.starts_with('.')
        })
}

/// The split shell's styles, scripts, fonts and icon at `/assets/{*path}`.
///
/// # Errors
/// 404 for a disallowed extension, an invalid path, or a missing file.
pub async fn asset(
    axum::extract::Path(path): axum::extract::Path<String>,
) -> Result<axum::response::Response, StatusCode> {
    let path = path.trim_start_matches('/');
    let Some(content_type) = asset_content_type(path).filter(|_| valid_asset_path(path)) else {
        warn!(path = %path, "asset path refused (404)");
        return Err(StatusCode::NOT_FOUND);
    };
    let bytes = read_frontend(path)?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, content_type),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

/// Read one frontend file, or explain why it is missing.
///
/// A missing file is a 404 rather than a boot failure: the container may
/// legitimately run the API without the page. "Legitimately" is doing work in
/// that sentence, so the warning says which of the two it is -- a deployed
/// image that forgot to ship `frontend/` is not the same as an operator who set
/// [`FRONTEND_DIR_ENV`] somewhere else, and only one of them is a bug.
fn read_frontend(name: &str) -> Result<Vec<u8>, StatusCode> {
    let path = std::path::Path::new(&frontend_dir()).join(name);
    std::fs::read(&path).map_err(|e| {
        warn!(
            path = %path.display(),
            error = %e,
            env = FRONTEND_DIR_ENV,
            "frontend file not served (404). If this is a deployed image, it does not contain \
             frontend/ -- the Dockerfile has to copy it."
        );
        StatusCode::NOT_FOUND
    })
}

/// The workstation at `/`.
///
/// `no-cache`, like the assets it loads. The shell names its styles and scripts
/// by path with no content hash in them, so a browser that reused a stored copy
/// could pair an old shell with new scripts -- which reads as "my changes are
/// not showing up" even after a refresh. This was the only frontend route that
/// carried no cache header and no validator at all, so a heuristic cache was
/// free to do exactly that.
///
/// # Errors
/// 404 when the shell is not present beside the binary.
pub async fn app_index() -> Result<axum::response::Response, StatusCode> {
    let bytes = read_frontend("index.html")?;
    let html = String::from_utf8(bytes).map_err(|e| {
        warn!("frontend/app/index.html is not valid UTF-8: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        html,
    )
        .into_response())
}

/// The symbol chat rooms at `/symbol-chat`.
///
/// # Errors
/// 404 when the page is not present beside the binary.
pub async fn symbol_chat_page() -> Result<axum::response::Response, StatusCode> {
    let bytes = read_frontend("symbol-chat.html")?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

/// The Discipline Guard dashboard at `/discipline-guard`.
///
/// # Errors
/// 404 when the page is not present beside the binary.
pub async fn discipline_guard_page() -> Result<axum::response::Response, StatusCode> {
    let bytes = read_frontend("discipline-guard.html")?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

/// The operator-only platform bot performance dashboard at `/platform-admin`.
///
/// The page is a static shell; every data route it calls requires
/// [`platform_algo_routes::PlatformAdmin`].
///
/// # Errors
/// 404 when the page is not present beside the binary.
pub async fn platform_admin_page() -> Result<axum::response::Response, StatusCode> {
    let bytes = read_frontend("platform-admin.html")?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

/// The news and events blog at `/news`.
///
/// # Errors
/// 404 when the page is not present beside the binary.
pub async fn news_page() -> Result<axum::response::Response, StatusCode> {
    let bytes = read_frontend("news.html")?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

/// The shell's script at `/app.js`.
///
/// # Errors
/// 404 when the shell is not present beside the binary.
pub async fn app_js() -> Result<axum::response::Response, StatusCode> {
    Ok((
        [
            (
                axum::http::header::CONTENT_TYPE,
                "text/javascript; charset=utf-8",
            ),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
        ],
        read_frontend("app.js")?,
    )
        .into_response())
}

/// The visual builder's model at `/builder.js`.
///
/// A separate file from `app.js` because it is a pure module -- no DOM, no
/// network -- and `tools/check_builder.mjs` loads the same bytes in Node to
/// check the documents it produces against the real validator.
///
/// # Errors
/// 404 when the shell is not present beside the binary.
pub async fn builder_js() -> Result<axum::response::Response, StatusCode> {
    Ok((
        [
            (
                axum::http::header::CONTENT_TYPE,
                "text/javascript; charset=utf-8",
            ),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
        ],
        read_frontend("builder.js")?,
    )
        .into_response())
}

/// The chart engine at `/chart_engine.wasm`.
///
/// The content type matters: `WebAssembly.instantiateStreaming` refuses a
/// response that is not `application/wasm`, and falling back to
/// `instantiate(arrayBuffer)` is a slower path nobody should need.
///
/// # Errors
/// 404 when the engine has not been built. `cargo run -p xtask --
/// build-frontend` puts it there.
pub async fn chart_wasm() -> Result<axum::response::Response, StatusCode> {
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "application/wasm"),
            // The engine changes with the code: a cached wasm is the OLD
            // chart long after the new one shipped. Same no-cache as app.js.
            (axum::http::header::CACHE_CONTROL, "no-cache"),
        ],
        read_frontend("chart_engine.wasm")?,
    )
        .into_response())
}

/// The Phase 5 chart, at `/mvp`.
///
/// Kept reachable rather than deleted: it is a working chart, `docs/02`
/// references it, and two ways to look at the same API is useful while the
/// workstation is new.
///
/// # Errors
/// 404 when the page is not present beside the binary.
pub async fn index() -> Result<axum::response::Html<String>, StatusCode> {
    let path = std::path::Path::new(MVP_DIR).join("index.html");
    match std::fs::read_to_string(&path) {
        Ok(html) => Ok(axum::response::Html(html)),
        Err(e) => {
            warn!(path = %path.display(), error = %e, "the MVP page is not served (404)");
            Err(StatusCode::NOT_FOUND)
        }
    }
}

/// Load the skill library.
///
/// Three outcomes, and the log has to tell them apart, because only one of them
/// is benign:
///
/// * the directory is **missing** -- a packaging error, or a bad
///   [`SKILLS_DIR_ENV`]. The agent will answer confidently with no methodology
///   behind it, which is precisely the failure [`SkillLibrary::load_dir`] says
///   it refuses to have;
/// * the directory is **present but empty** -- also worth saying out loud;
/// * it **loaded** -- report the count.
///
/// A missing directory used to log `skills loaded count=0` at INFO, which is
/// how a deploy that shipped no skills at all looked like a healthy one. The
/// gateway still starts, because a running API that answers "no matching skill"
/// beats a boot loop -- but it does not get to be quiet about it.
pub fn load_skills() -> SkillLibrary {
    let dir = std::env::var(SKILLS_DIR_ENV).unwrap_or_else(|_| "skills".into());

    if !std::path::Path::new(&dir).exists() {
        warn!(
            dir = %dir,
            env = SKILLS_DIR_ENV,
            "skills directory does not exist: starting with an EMPTY library. The agent will \
             report \"no matching skill\" for every question. A deployed image must contain \
             skills/ -- the Dockerfile has to copy it."
        );
        return SkillLibrary::new();
    }

    match SkillLibrary::load_dir(&dir) {
        Ok(library) if library.is_empty() => {
            warn!(dir = %dir, "skills directory holds no skill documents");
            library
        }
        Ok(library) => {
            tracing::info!(count = library.len(), dir = %dir, "skills loaded");
            library
        }
        Err(e) => {
            warn!(dir = %dir, error = %e, "skills not loaded; starting with an empty library");
            SkillLibrary::new()
        }
    }
}

/// Build the session signer if a secret is configured, otherwise leave it
/// absent.
///
/// Non-fatal like the database: a deployment without `JWT_SECRET` still serves
/// health and market data, and `/auth/*` answers 503 saying exactly what is
/// missing. Generating a secret here would invalidate every token on restart,
/// and defaulting one would be a backdoor.
pub fn build_auth() -> Option<Arc<AuthConfig>> {
    match AuthConfig::from_env() {
        Ok(config) => {
            tracing::info!("JWT_SECRET set; /auth endpoints enabled");
            Some(Arc::new(config))
        }
        Err(e) => {
            warn!("{e}");
            None
        }
    }
}

/// Build the credential vault if `BROKER_KEK` is configured.
///
/// # Errors
/// None — the failure is reported, not raised, for the same reason as
/// [`build_auth`]: a deployment that has not set the variable should still
/// serve charts and say which routes cannot work, rather than refuse to boot.
/// The difference from `build_auth` is what it costs to get wrong later, and
/// the log line says it: this key cannot be regenerated, because the rows it
/// sealed can only be opened by this exact value.
pub fn build_vault() -> Option<Arc<trading_engine::SecretVault>> {
    match trading_engine::SecretVault::from_env() {
        Ok(vault) => {
            tracing::info!(
                kek_fingerprint = vault.fingerprint(),
                "BROKER_KEK set; users can connect their own broker accounts"
            );
            Some(Arc::new(vault))
        }
        Err(e) => {
            warn!("{e} /brokers will answer 503, so no user can connect an exchange account.");
            None
        }
    }
}

/// Liveness: is the process up?
async fn healthz() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        database: "unknown",
    })
}

/// `GET /capabilities`
///
/// What this deployment can do and how fresh its data is, in one document.
///
/// Public, like the market routes and for the same reason (`docs/12`): none of
/// it is anybody's data. It names which dependencies are configured and how old
/// the newest bar is -- facts about the platform, not about its users.
///
/// Exists because every capability here is optional at startup, and the
/// alternative was a user discovering each absence by walking into it: typing a
/// question, waiting a minute, and being told the agent was never configured.
/// Answering that before they start is the difference between a deployment with
/// limits and a deployment that looks broken.
async fn capability_report(State(state): State<AppState>) -> Json<capabilities::CapabilityReport> {
    Json(capabilities::report(&state, now_ns()))
}

/// The broker/product capability catalog (market-data's broker registry):
/// which data channels each product serves and which features require what.
/// The frontend grays out unavailable features per instrument from this, and
/// the agent reads it before promising a feature an instrument cannot serve.
async fn broker_capability_catalog() -> Json<serde_json::Value> {
    Json(::market_data::broker::capability_catalog())
}

/// Readiness: can we serve traffic (i.e. is the database reachable)?
async fn readyz(State(state): State<AppState>) -> (StatusCode, Json<HealthResponse>) {
    let db_ok = match &state.db {
        Some(db) => db.health().await.is_ok(),
        None => false,
    };

    if db_ok {
        (
            StatusCode::OK,
            Json(HealthResponse {
                status: "ok",
                database: "up",
            }),
        )
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(HealthResponse {
                status: "not ready",
                database: "down",
            }),
        )
    }
}
