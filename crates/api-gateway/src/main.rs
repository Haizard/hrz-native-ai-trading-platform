//! The `api-gateway` binary.
//!
//! Everything that decides anything is in the library next to this file; what
//! remains here is reading the environment, wiring the state, and serving. That
//! split exists so `tests/` can build the same router this binary serves --
//! see the note at the top of `lib.rs`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tracing::{error, info, warn};

use ai_agent::{Agent, AgentConfig, SkillLibrary};
use api_gateway::bots::{BotSupervisor, FeedMode};
use api_gateway::rate_limit::{RateLimit, RateLimiter};
use api_gateway::tickers;
use api_gateway::{AppState, build_auth, build_vault, load_skills, router};
use db::Database;
use observability::QueueSink;
use observability::metrics::Registry;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Load .env if present. Never required -- in deployment the values come
    // from the platform's environment.
    if dotenvy::dotenv().is_ok() {
        eprintln!("loaded .env");
    }

    // `LOG_FORMAT=json` for machine-readable logs in deployment; the default is
    // the human-readable line format so local runs stay readable.
    observability::init_logging("api-gateway");

    // Bind the port before any other initialization. A managed host's TCP probe
    // must see an open socket within seconds; a slow dependency (database,
    // sandbox compilation, worker self-test) that runs first makes the process
    // look dead and gets it killed even though it would eventually serve. The
    // kernel queues connections in the listener backlog until `axum::serve`
    // starts accepting them.
    let default_addr = if cfg!(debug_assertions) {
        "127.0.0.1:8080"
    } else {
        "0.0.0.0:8080"
    };
    let addr: SocketAddr = std::env::var("BIND_ADDR")
        .or_else(|_| std::env::var("PORT").map(|port| format!("0.0.0.0:{port}")))
        .unwrap_or_else(|_| default_addr.to_string())
        .parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(%addr, "api-gateway port open");

    // A missing or slow database must not hold the listener hostage: a managed
    // host's startup probe will kill a process that has not bound its port
    // within ten seconds. The route layer already degrades honestly without a
    // DB (healthz still answers, data routes answer 503), so bound the connect
    // attempt and start serving either way.
    let db = match tokio::time::timeout(Duration::from_secs(5), Database::from_env()).await {
        Ok(Ok(db)) => {
            info!("database connection verified");
            Some(Arc::new(db))
        }
        Ok(Err(e)) => {
            error!("database unavailable: {e}");
            None
        }
        Err(_) => {
            error!("database connection timed out after 5s; serving without a database");
            None
        }
    };

    let skills = load_skills();
    let agent = build_agent(&skills);
    let auth = build_auth();
    // Users' own exchange credentials (`0007`). Optional like every other
    // dependency: without it the platform still analyses, and `/brokers` says
    // what is missing rather than failing anonymously.
    let vault = build_vault();

    let feed = FeedMode::from_env();
    if feed == FeedMode::Off {
        info!(
            "MARKET_FEED is off: crypto feeds are disabled; configured ALPACA:/OANDA: symbols can still poll closed candles"
        );
    }
    let bots = Arc::new(match std::env::var("MARKET_HISTORY_SOURCE") {
        Ok(source) => BotSupervisor::with_history_source(
            feed,
            db::MarketDataSource::new(source).map_err(anyhow::Error::from)?,
        ),
        Err(std::env::VarError::NotPresent) => BotSupervisor::new(feed),
        Err(error) => return Err(error.into()),
    });
    info!(
        source = %bots.history_source(),
        "Pine-Lite retained flow/depth history source selected"
    );

    // Chart history older than the in-memory buffer is fetched from the venue
    // and dropped, not stored: `MARKET_REST_URL` exists so a test or a proxy can
    // point it somewhere else.
    let backfill = market_data::BackfillClient::new(
        std::env::var("MARKET_REST_URL").unwrap_or_else(|_| "https://api.binance.com".to_string()),
    );

    // One window service, over the same buffer the feeds fill, built from the
    // same venue client. Constructed from the supervisor's own registries
    // rather than fresh ones: a second `HistoryRegistry` would be a second,
    // permanently empty answer to the same question, which is the shape of the
    // defect this replaced.
    let mut windows =
        market_data::WindowService::new(bots.history(), bots.live(), backfill.clone())
            .with_deriv(market_data::deriv::DerivClient::from_env())
            .with_deribit_options(market_data::DeribitOptionsClient::new());
    let alpaca_client = market_data::external_candles::AlpacaClient::from_env()?;
    match &alpaca_client {
        Some(client) => {
            windows = windows.with_alpaca(client.clone());
            info!("Alpaca IEX historical candles enabled");
        }
        None => info!("Alpaca credentials unset; ALPACA: symbols report unavailable"),
    }
    let oanda_client = market_data::external_candles::OandaClient::from_env()?;
    match &oanda_client {
        Some(client) => {
            windows = windows.with_oanda(client.clone());
            info!("OANDA practice historical candles enabled");
        }
        None => info!("OANDA_API_TOKEN unset; OANDA: symbols report unavailable"),
    }
    bots.configure_external_windows(windows.clone());
    bots.configure_external_streams(alpaca_client, oanda_client);

    // The venue's own listing, for search and validation. Fetched lazily on
    // first use rather than here, so a venue that is slow or unreachable at boot
    // delays a symbol lookup instead of delaying the whole process -- and so a
    // cold start's first chart does not wait on a 2 MB payload it does not need.
    let symbols = market_data::SymbolIndex::new();
    let market_scan_symbols = match std::env::var("MARKET_SCAN_SYMBOLS") {
        Ok(raw) => api_gateway::scan_routes::parse_symbols(&raw),
        Err(std::env::VarError::NotPresent) => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    if !market_scan_symbols.is_empty() {
        info!(
            count = market_scan_symbols.len(),
            "MARKET_SCAN_SYMBOLS adds configured instruments to the default scan universe"
        );
    }

    let agent_limits = Arc::new(RateLimiter::new(RateLimit::from_env()));
    let limit = agent_limits.limit();
    info!(
        per_minute = limit.per_minute,
        burst = limit.burst,
        "/agent rate limit"
    );

    // Alerts are raised by a background rule evaluation, not by the code paths
    // that trip them -- a kill-switch must report itself even if the code that
    // tripped it is about to panic.
    let alert_queue = std::env::var("ALERT_WEBHOOK_URL").ok().map(|url| {
        info!(%url, "alerts will be forwarded to a webhook");
        Arc::new(QueueSink::new())
    });
    if alert_queue.is_none() {
        info!("ALERT_WEBHOOK_URL is not set; alerts go to the log and the audit trail only");
    }

    // The watchlist's feeds start with the process rather than on the first
    // chart that asks. A feed only begins when something requests its symbol, so
    // without this a freshly deployed gateway has an empty buffer and answers
    // its first chart entirely from the venue -- slower, and the buffer stays
    // empty for the one request that would have warmed it.
    for symbol in api_gateway::market_routes::watchlist() {
        bots.ensure_feed_for(symbol);
    }

    // And they are closed again when nobody wants them. A feed is a websocket
    // plus a builder per resolution plus RAM, and `ensure_feed_for` is reached
    // by routes -- so without a ceiling and a sweep, how many sockets this
    // process holds open is decided by how many symbol strings a client cares
    // to send. See `MAX_ACTIVE_FEEDS`.
    bots.spawn_reaper();

    // One handle, taken before the watchlist's feeds open: `ensure_feed_for`
    // reaches the engine through the supervisor itself, so the state only has
    // to share what the routes read.
    let bots_events = bots.events();

    // docs/38 Phase A: the agent's backtest runner, over the same window
    // service the charts read — the agent's base rates and the user's chart
    // come from one tape. Skills resolve to the shipped strategy documents.
    // Built before the state struct because `windows` moves into it.
    let research = Arc::new(api_gateway::research::WindowBacktestRunner::new(
        windows.clone(),
        api_gateway::strategy_routes::STRATEGY_DIR,
    ));

    // The agent's web search, over the deployment's SearXNG instance. Optional
    // like the other capabilities: unset means the tool reports the absence
    // rather than the deployment refusing to boot.
    let web_search = api_gateway::searxng::SearxngSearcher::from_env();
    match &web_search {
        Some(_) => tracing::info!("SEARXNG_BASE_URL set; the agent's search_web tool is enabled"),
        None => tracing::info!(
            "SEARXNG_BASE_URL unset; the agent's search_web tool will report itself unconfigured"
        ),
    }

    let sandbox = Arc::new(sandbox::Sandbox::new().expect("the embedded guest module compiles"));
    #[cfg(target_os = "linux")]
    let pine_preview: Arc<dyn api_gateway::pine_preview_runner::PinePreviewExecutor> = {
        let fallback = || {
            Arc::new(api_gateway::pine_preview_runner::InProcessPinePreview::new(
                Arc::clone(&sandbox),
            )) as Arc<dyn api_gateway::pine_preview_runner::PinePreviewExecutor>
        };
        match api_gateway::pine_preview_runner::PinePreviewWorker::from_env() {
            Ok(worker) => match worker.validate_isolation().await {
                Ok(()) => Arc::new(worker)
                    as Arc<dyn api_gateway::pine_preview_runner::PinePreviewExecutor>,
                Err(error) => {
                    warn!(%error, "Pine preview worker isolation self-test failed; falling back to in-process previews");
                    fallback()
                }
            },
            Err(error) => {
                warn!(%error, "Pine preview worker unavailable; falling back to in-process previews");
                fallback()
            }
        }
    };
    #[cfg(not(target_os = "linux"))]
    let pine_preview: Arc<dyn api_gateway::pine_preview_runner::PinePreviewExecutor> = Arc::new(
        api_gateway::pine_preview_runner::InProcessPinePreview::new(Arc::clone(&sandbox)),
    );

    let state = AppState {
        econ: api_gateway::econ_routes::EconStore::default(),
        // Subscriptions need a store. Without one, billing routes say so and
        // every gated route behaves as Free rather than inventing a plan.
        billing: db.as_ref().map(|database| {
            let service = api_gateway::billing::BillingService::from_env(Arc::clone(database));
            match service.mode() {
                api_gateway::billing::BillingMode::Internal => info!(
                    "BILLING_MODE=internal: subscriptions are granted by the API without a \
                     payment provider"
                ),
                api_gateway::billing::BillingMode::Provider => {
                    info!("BILLING_MODE=provider: subscriptions activate through signed webhooks")
                }
            }
            Arc::new(service)
        }),
        db,
        agent,
        skills: Arc::new(skills),
        auth,
        bots,
        events: Arc::clone(&bots_events),
        captures: api_gateway::captures::CaptureBuffer::default(),
        backfill,
        windows,
        symbols,
        // docs/38: catalog from the leaf crate, provider truth from
        // market-data, assembled here once. Read-only for the process's life.
        capability_registry: Arc::new(capabilities::Registry::new(
            capabilities::descriptor::STANDARD,
            market_data::exchanges::profile::standard(),
        )),
        research,
        web_search,
        market_scan_symbols,
        agent_limits,
        metrics: Registry::global_handle(),
        binance_base_url: trading_engine::binance_base_url(),
        vault,
        alert_queue: alert_queue.clone(),
        sandbox,
        pine_preview,
        pine_preview_slots: Arc::new(tokio::sync::Semaphore::new(4)),
        tickers: Arc::new(tickers::TickerCache::new()),
        platform_algo: Arc::new(api_gateway::platform_algo_routes::PlatformAlgoRuntime::from_env()),
    };

    api_gateway::metrics::spawn_alert_task(state.clone());
    if let (Some(queue), Ok(url)) = (alert_queue, std::env::var("ALERT_WEBHOOK_URL")) {
        api_gateway::metrics::spawn_webhook_task(url, queue);
    }

    // Indicator workspace alert delivery: monitors bot decisions for events
    // that match enabled alert preferences and delivers via webhook.
    if let Some(db) = &state.db {
        let indicator_webhook = std::env::var("INDICATOR_ALERT_WEBHOOK_URL")
            .ok()
            .or_else(|| std::env::var("ALERT_WEBHOOK_URL").ok());
        let indicator_state = api_gateway::indicator_alerts::AlertDeliveryState {
            db: db.clone(),
            webhook_url: indicator_webhook,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        };
        let events_rx = state.bots.subscribe_events();
        let market_rx = state.events.subscribe_all();
        api_gateway::indicator_alerts::spawn_indicator_alert_delivery(
            indicator_state,
            events_rx,
            market_rx,
        );

        // The zone watcher (docs/48): monitors check in from their own task, so a
        // slow tick never holds the market loops.
        api_gateway::watcher::spawn(state.clone());
        api_gateway::auto_thesis::spawn(state.clone());
        api_gateway::platform_algo_routes::spawn(state.clone());

        // Retention: the market tables have no other bound. `xtask collect`
        // and the backfills write candles, trades and book snapshots; without
        // this task the 6 GB database grows until something else is the first
        // to notice. The policy comes from `RETENTION_*` env vars with
        // documented defaults, and the first pass runs immediately.
        db::spawn_retention_task(db.pool().clone());
        info!(
            interval_secs = db::RETENTION_INTERVAL_SECS,
            trades_days = db::DEFAULT_TRADES_DAYS,
            orderbook_days = db::DEFAULT_ORDERBOOK_DAYS,
            "retention task scheduled"
        );
    }

    // The econ store is shared with the refresh task BEFORE the router
    // consumes the state.
    let econ_store = state.econ.clone();
    let app = router(state);

    // The economic engine's first fetch: NFP and CPI on boot, then every
    // six hours. A failed fetch logs and retries on the next tick -- the
    // routes answer honestly empty rather than inventing a release.
    {
        let store = econ_store;
        tokio::spawn(async move {
            loop {
                if let Err(e) = api_gateway::econ_routes::refresh_releases(&store, "nfp").await {
                    tracing::warn!("econ refresh (nfp): {e}");
                }
                if let Err(e) = api_gateway::econ_routes::refresh_releases(&store, "cpi").await {
                    tracing::warn!("econ refresh (cpi): {e}");
                }
                for kind in ["fomc", "claims", "pce", "gdp"] {
                    if let Err(e) = api_gateway::econ_routes::refresh_fred(&store, kind).await {
                        tracing::warn!("econ refresh ({kind}): {e}");
                    }
                }
                if let Err(e) = api_gateway::econ_routes::refresh_news(&store).await {
                    tracing::warn!("news refresh: {e}");
                }
                // The release window: within twenty minutes of a scheduled
                // release the engine polls every thirty seconds until the
                // number lands; the rest of the time, every six hours.
                let now_ns = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as i64)
                    .unwrap_or(0);
                let next_nfp = market_data::econ::next_nfp_release(now_ns);
                let in_window = (next_nfp - now_ns) < 20 * 60 * 1_000_000_000
                    && (next_nfp - now_ns) > -30 * 60 * 1_000_000_000;
                let sleep_secs = if in_window { 30 } else { 6 * 3600 };
                tokio::time::sleep(std::time::Duration::from_secs(sleep_secs)).await;
            }
        });
    }
    info!(%addr, "api-gateway listening");
    axum::serve(listener, app).await?;
    Ok(())
}

/// Build the deployment's primary agent from the environment, if configured.
///
/// The output cap can be lowered for fallback providers whose quota is per
/// output-token-per-minute (Groq's free tier is 1000). A smaller cap lets the
/// fallback chain actually answer instead of being rejected before generation.
fn agent_config_from_env() -> AgentConfig {
    let mut config = AgentConfig::default();
    if let Ok(raw) = std::env::var("AI_MAX_TOKENS") {
        if let Ok(tokens) = raw.trim().parse::<u32>() {
            if tokens > 0 {
                config.max_tokens = tokens;
            }
        }
    }
    config
}

/// The provider is chosen by `AI_PROVIDER` (default `bedrock`, which keeps
/// the original `AWS_BEDROCK_*` contract intact); the Chat Completions family
/// reads `AI_MODEL` / `AI_API_KEY` / `AI_BASE_URL`. Users can still bring
/// their own provider through `/agent/provider-config`, which overrides this
/// per user -- this is only the default everyone gets.
fn build_agent(skills: &SkillLibrary) -> Option<Arc<Agent>> {
    match ai_agent::from_deployment_env() {
        Ok((client, model)) => {
            info!(model = %model, provider = client.name(), "primary AI model configured; /agent endpoints enabled");
            Some(Arc::new(Agent::new(
                client,
                skills.clone(),
                agent_config_from_env(),
            )))
        }
        Err(e) => {
            warn!(
                "no primary AI model; /agent endpoints will 503 unless a user stores their \
                   own provider config: {e}"
            );
            None
        }
    }
}
