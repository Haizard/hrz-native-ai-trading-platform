//! `/candles` (`docs/12`) -- what the chart draws.
//!
//! ## Time is milliseconds on the wire
//!
//! Everything internal is unix **nanoseconds**, but `from`/`to` come in as
//! milliseconds because that is what `Date.now()` produces in a browser and
//! what every charting library expects. The conversion happens here, at the
//! edge, and nowhere else -- the same rule as the database boundary.
//!
//! `open_time` in the response stays in nanoseconds because it is the
//! `Candle` type's own field, and reformatting it here would mean the API and
//! the engine disagree about what a timestamp is.
//!
//! ## Nothing here is read from the database
//!
//! Market data is **not persisted**. The database is a free tier with 6 GB for
//! every symbol of every market this platform will carry, and one symbol's
//! trades are about 110 MB a day, so five symbols would fill it in under a
//! fortnight. Instead:
//!
//! * **recent** bars come from [`market_data::HistoryRegistry`], a bounded
//!   buffer in RAM fed by the live trade stream;
//! * **older** bars are fetched from the venue's REST API on demand and are
//!   not kept afterwards.
//!
//! So this route answers by merging two sources, and it says which part of the
//! window each one covered -- see [`CandlesResponse::source`]. A cold process
//! answers entirely from the venue, which is slower but correct; a warm one
//! answers the recent part with no network call at all.
//!
//! ## The merge itself is not written here
//!
//! It used to be. This module held its own RAM-then-venue merge with its own
//! overlap rule, and the agent held a different one (Postgres), so the chart
//! and the AI could and did disagree about the same bar. Both now call
//! [`market_data::WindowService`], which is the single implementation of "what
//! is the series for this symbol and resolution over this span". What remains
//! here is the HTTP shape of the answer.

use axum::extract::State;
use axum::Json;
use serde::{Deserialize, Serialize};
use tracing::debug;

use analytics_core::types::Candle;
use analytics_core::Timeframe;

use crate::error::ApiError;
use crate::extract::ApiQuery;
use crate::AppState;

/// Query parameters for `GET /candles`.
#[derive(Debug, Deserialize)]
pub struct CandlesQuery {
    /// Instrument, e.g. `BTCUSDT`.
    pub symbol: String,
    /// Resolution, e.g. `5m`.
    pub timeframe: String,
    /// Window start, unix **milliseconds**, inclusive.
    pub from: Option<i64>,
    /// Window end, unix **milliseconds**, exclusive.
    pub to: Option<i64>,
    /// How many candles to return when no window is given.
    pub limit: Option<usize>,
}

/// Where the bars in a response came from.
///
/// A single count cannot say whether the window was cheap or expensive, and
/// "the chart took four seconds to open" is a question about this, not about
/// the candles. `memory` bars cost nothing; `venue` bars cost one REST round
/// trip per thousand, and if a window is slow this is the number that explains
/// it.
#[derive(Debug, Serialize)]
pub struct CandleSourceResponse {
    /// Bars served from the in-memory buffer.
    pub memory: usize,
    /// Bars fetched from the venue because the buffer did not reach back far
    /// enough.
    pub venue: usize,
}

/// Response of `GET /candles`.
#[derive(Debug, Serialize)]
pub struct CandlesResponse {
    /// Instrument.
    pub symbol: String,
    /// Resolution.
    pub timeframe: String,
    /// Candles, oldest first. `open_time` is unix nanoseconds.
    pub candles: Vec<Candle>,
    /// Where the bars came from.
    pub source: CandleSourceResponse,
    /// The plan's history depth in days; `-1` for unlimited.
    pub history_days: i64,
    /// Whether the requested window reached past the plan's depth and was
    /// shortened. The shell uses it to offer an upgrade rather than silently
    /// showing a chart that starts later than the user asked.
    pub history_clamped: bool,
}

/// Most candles a single request may return.
const MAX_LIMIT: usize = 5000;

/// `GET /candles`
pub async fn candles(
    State(state): State<AppState>,
    user: crate::auth::OptionalUserContext,
    ApiQuery(query): ApiQuery<CandlesQuery>,
) -> Result<Json<CandlesResponse>, ApiError> {
    let timeframe: Timeframe = query.timeframe.parse().map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::BAD_REQUEST,
            format!("unknown timeframe `{}`", query.timeframe),
        )
    })?;
    let symbol = query.symbol.to_uppercase();

    // A chart is entitled to a live feed even before any bot is running, and
    // without this the buffer never fills and every request pays for the venue.
    // `touch_feed` after it, so a symbol being looked at is not reclaimed as
    // idle while it is on screen -- `ensure_feed_for` alone only says the feed
    // exists, and the sweep reads *use*, not existence. Deriv symbols route to
    // the Deriv tick feed (run_market_feed's own arm); everything else to the
    // crypto venue feed.
    state.bots.ensure_feed_for(&symbol);
    state.bots.touch_feed(&symbol);

    let limit = query.limit.unwrap_or(500).clamp(1, MAX_LIMIT);
    let history = state.bots.history();

    let (from_ns, to_ns) = match (query.from, query.to) {
        (Some(from_ms), Some(to_ms)) => (ms_to_ns(from_ms), ms_to_ns(to_ms)),
        _ => window_ending_at_newest(&history, &symbol, timeframe, limit),
    };

    // History depth is a plan entitlement, not a hard cap: a Free request for
    // a year keeps working and simply starts at the end of the entitled
    // window. Anonymous callers are Free when billing is configured; a
    // deployment without billing keeps the old unrestricted behavior.
    let history_days = match user.0 {
        Some(user) => crate::billing::entitlements_optional(&state, Some(user.user_id))
            .await?
            .map_or(-1, |entitlements| entitlements.limits.history_days),
        None if state.billing.is_some() => {
            crate::billing::plan(crate::billing::PlanId::Free)
                .limits
                .history_days
        }
        None => -1,
    };
    let mut history_clamped = false;
    let from_ns = if history_days >= 0 {
        let oldest = to_ns - history_days * 86_400 * 1_000_000_000;
        if from_ns < oldest {
            history_clamped = true;
            oldest
        } else {
            from_ns
        }
    } else {
        from_ns
    };

    let (candles, source) = candles_in(&state, &symbol, timeframe, from_ns, to_ns).await;

    Ok(Json(CandlesResponse {
        symbol,
        timeframe: timeframe.to_string(),
        candles,
        source,
        history_days,
        history_clamped,
    }))
}

/// `GET /script-candles`
///
/// The one deliberate exception to this module's RAM/venue rule. Pine
/// scripts may name a symbol the live feed does not carry (a gold pair, a
/// synthetic feed, a historical dataset). Their candles were backfilled by
/// the workspace preview and live in Postgres, but `/candles` correctly
/// refuses to invent a live feed for them. The browser's script pool needs a
/// way to read that stored series; this route is that way, and it reports
/// the bars as `memory` so a client never mistakes them for a live venue
/// answer.
pub async fn script_pool_candles(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<CandlesQuery>,
) -> Result<Json<CandlesResponse>, ApiError> {
    let timeframe: Timeframe = query.timeframe.parse().map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::BAD_REQUEST,
            format!("unknown timeframe `{}`", query.timeframe),
        )
    })?;
    let symbol = query.symbol.to_uppercase();
    let limit = query.limit.unwrap_or(500).clamp(1, MAX_LIMIT);
    let to_ns = query.to.map_or_else(crate::now_ns, ms_to_ns);
    // A backfilled pool can be days old: a "last N bars" window from `now`
    // would miss it entirely. Read a wide default window and return its newest
    // `limit` bars; an explicit from/to from the caller is still honoured.
    let from_ns = query
        .from
        .map_or(to_ns - 30 * 86_400 * 1_000_000_000, ms_to_ns);
    let database = state.db.as_ref().ok_or_else(|| {
        ApiError::unavailable("the script pool needs a database; none is configured")
    })?;
    let timeframes = std::collections::BTreeMap::from([("sec".to_string(), timeframe)]);
    let mut candles = db::loading::load_timeframe_series(
        database.pool(),
        &symbol,
        &timeframes,
        from_ns,
        to_ns,
        timeframe,
    )
    .await
    .ok()
    .and_then(|series| series.get("sec").cloned())
    .unwrap_or_default();
    if candles.len() > limit {
        let start = candles.len() - limit;
        candles.drain(..start);
    }
    Ok(Json(CandlesResponse {
        symbol,
        timeframe: timeframe.to_string(),
        source: CandleSourceResponse {
            memory: candles.len(),
            venue: 0,
        },
        candles,
        history_days: -1,
        history_clamped: false,
    }))
}

/// The window for "the most recent `limit` bars".
///
/// Measured from the newest bar this process knows about, not from `now` -- the
/// latter returns nothing at all on a symbol that stopped updating an hour ago,
/// which is indistinguishable from a symbol nobody has asked for yet.
pub(crate) fn window_ending_at_newest(
    history: &market_data::HistoryRegistry,
    symbol: &str,
    timeframe: Timeframe,
    limit: usize,
) -> (i64, i64) {
    let width = timeframe.nanos();
    let span = i64::try_from(limit).unwrap_or(i64::MAX) * width;

    match history.newest(symbol, timeframe) {
        Some(newest) => (newest - span, newest + width),
        None => {
            let now = crate::now_ns();
            (now - span, now)
        }
    }
}

/// Bars for `[from_ns, to_ns)`, from RAM first and the venue for the rest.
///
/// Shared by `/candles` and `/footprint` so the two charts cannot disagree
/// about what a candle is: one source of bars, two renderings of them.
///
/// A thin layer over [`market_data::WindowService`], which is the same call the
/// agent makes. It reports the *venue* count rather than the merge's own tally,
/// so what a client sees here and what a bot reasons over are the same series.
pub(crate) async fn candles_in(
    state: &AppState,
    symbol: &str,
    timeframe: Timeframe,
    from_ns: i64,
    to_ns: i64,
) -> (Vec<Candle>, CandleSourceResponse) {
    match state
        .windows
        .candles(symbol, timeframe, from_ns, to_ns)
        .await
    {
        Ok(window) => {
            if window.source.venue > 0 {
                debug!(provenance = %window.provenance(), "served from the venue");
            }
            let source = CandleSourceResponse {
                memory: window.source.memory,
                venue: window.source.venue,
            };
            (window.candles, source)
        }
        // A chart that can draw the recent part of its window beats one that
        // draws nothing because a deeper page failed. The service already
        // degrades to RAM for a refused venue fetch; reaching here means the
        // request itself failed, so the buffer is still worth serving -- and
        // `source` says the window is incomplete.
        Err(e) => {
            tracing::warn!(
                symbol, %timeframe, error = %e,
                "the venue would not serve history for this window"
            );
            let candles = state
                .bots
                .history()
                .series(symbol, timeframe)
                .range(from_ns, to_ns);
            let memory = candles.len();
            (candles, CandleSourceResponse { memory, venue: 0 })
        }
    }
}

/// Milliseconds to nanoseconds, saturating rather than wrapping.
fn ms_to_ns(ms: i64) -> i64 {
    ms.saturating_mul(1_000_000)
}

// ---------------------------------------------------------------------------
// GET /symbols -- what is loaded, and over what window
// ---------------------------------------------------------------------------

/// One resolution's coverage, as a client sees it.
#[derive(Debug, Serialize)]
pub struct TimeframeCoverageResponse {
    /// The resolution, as stored.
    pub timeframe: String,
    /// How many candles are stored.
    pub candles: i64,
    /// The oldest candle's open time, unix nanoseconds.
    pub first: i64,
    /// The newest candle's open time, unix nanoseconds.
    pub last: i64,
    /// How many candles a complete series over that span would hold, when the
    /// resolution is one this platform knows.
    pub expected: Option<i64>,
    /// How many are missing from the span.
    ///
    /// This is the number that matters, and the reason the route exists. A
    /// count alone is reassuring and says nothing: this project has already
    /// lost real time to a table holding six months of 5m and two days of 1m,
    /// where a strategy's coarse timeframe silently resampled to twelve candles
    /// and a six-month backtest reported zero trades.
    pub missing: Option<i64>,
}

/// Everything loaded for one symbol.
#[derive(Debug, Serialize)]
pub struct SymbolResponse {
    /// The instrument.
    pub symbol: String,
    /// One entry per resolution, ordered by resolution.
    pub timeframes: Vec<TimeframeCoverageResponse>,
    /// A warning when one resolution covers much less history than another.
    ///
    /// Absent when the spans are comparable. Present, it says which resolution
    /// is thin and by how much -- because that is the fact that turns into a
    /// backtest reporting zero trades, and it is invisible from a candle count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_note: Option<String>,
}

/// The instruments this deployment is willing to chart.
///
/// Read once from `MARKET_SYMBOLS` (comma-separated). It exists because
/// `GET /symbols` cannot be answered from the buffer alone any more: the buffer
/// is empty on a cold start, and a page whose instrument list is empty cannot
/// ask for anything -- so it can never fill the buffer. The watchlist breaks
/// that deadlock by naming what the platform *can* chart, which is anything the
/// venue serves, since history is fetched on demand.
///
/// Defaults to `BTCUSDT` so a deployment with no configuration is a working
/// chart rather than an empty one.
///
/// ## What this is not
///
/// It is **not** the set of symbols the platform accepts. It used to be, and
/// that was a defect rather than a simplification: a chart that could draw any
/// Binance symbol refused one nobody had listed, and the refusal named a
/// variable the user has never heard of. The authority on what exists is the
/// venue -- see [`search_symbols`] and [`market_data::SymbolIndex`]. This list
/// now means only "keep these feeds warm from boot", which is a performance
/// choice rather than a permission.
pub fn watchlist() -> &'static [String] {
    static WATCHLIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

    WATCHLIST.get_or_init(|| {
        let raw = std::env::var("MARKET_SYMBOLS").unwrap_or_default();
        let mut out: Vec<String> = raw
            .split(',')
            .map(|s| s.trim().to_uppercase())
            .filter(|s| !s.is_empty())
            .collect();
        if out.is_empty() {
            out.push("BTCUSDT".to_string());
        }
        out
    })
}

// ---------------------------------------------------------------------------
// GET /symbols/search -- what the venue offers, and whether a symbol is real
// ---------------------------------------------------------------------------

/// Query parameters for `GET /symbols/search`.
#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    /// Free text: a symbol, a base asset, a quote asset, or part of any.
    #[serde(default)]
    pub q: String,
    /// Most results to return.
    pub limit: Option<usize>,
}

/// One instrument, as a client sees it.
#[derive(Debug, Serialize)]
pub struct InstrumentResponse {
    /// The symbol as the venue spells it, e.g. `BTCUSDT`.
    pub symbol: String,
    /// Base asset, e.g. `BTC`.
    pub base: String,
    /// Quote asset, e.g. `USDT`.
    pub quote: String,
    /// Whether the venue is currently accepting orders for it.
    pub trading: bool,
}

/// Response of `GET /symbols/search`.
#[derive(Debug, Serialize)]
pub struct SearchResponse {
    /// What was asked for, echoed so a client can drop a stale answer.
    pub query: String,
    /// The matches, best first.
    pub results: Vec<InstrumentResponse>,
    /// How many instruments the venue offers in total.
    pub indexed: usize,
    /// When the listing was fetched, unix nanoseconds. `null` when the index is
    /// empty, in which case `results` is empty for a reason that has nothing to
    /// do with the query.
    pub fetched_at: Option<i64>,
    /// Whether the listing is stale or missing.
    ///
    /// Reported rather than hidden because it changes what an empty result
    /// means: "the venue does not offer that" and "we could not reach the venue"
    /// are different answers, and only the first is the user's problem.
    pub stale: bool,
    /// A sentence explaining the current state, when there is something to say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Most results a search may return.
///
/// Large on purpose: the watchlist's default view asks for the venue's whole
/// listing (`q=` empty), so the ceiling is "every instrument a major venue
/// lists", not "one screen of suggestions". The shell pages nothing and a
/// truncated default list is the "my watchlist is missing symbols" report.
const MAX_SEARCH_LIMIT: usize = 2_000;

/// `GET /symbols/search`
///
/// ## Why search goes to the venue rather than to `MARKET_SYMBOLS`
///
/// The platform's premise is that it works for any market, not just the one the
/// operator happened to configure. A search over a deployment's watchlist would
/// answer "we have never heard of `ETHUSDT`" to a user looking at a venue that
/// trades it -- and the platform would be wrong about a fact it can check.
pub async fn search_symbols(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<SearchQuery>,
) -> Result<Json<SearchResponse>, ApiError> {
    let limit = query.limit.unwrap_or(25).clamp(1, MAX_SEARCH_LIMIT);
    let q = query.q.trim().to_uppercase();

    // Best-effort refresh before answering. A failure leaves the previous index
    // in place: a user asking what symbols exist should not be told the platform
    // cannot look them up when it can, from the copy it already holds.
    state.symbols.refresh_if_stale(&state.backfill).await;

    let mut results: Vec<InstrumentResponse> = state
        .symbols
        // Merge before applying the requested limit. Otherwise an empty
        // query fills its first page with Binance rows and silently drops the
        // separate Deriv catalogue at the end of the list.
        .search(&q, MAX_SEARCH_LIMIT)
        .into_iter()
        .map(|instrument| InstrumentResponse {
            symbol: instrument.symbol,
            base: instrument.base,
            quote: instrument.quote,
            trading: instrument.trading,
        })
        .collect();

    // Deriv is a separate venue and is not present in Binance's exchangeInfo
    // index. Include the supported Deriv catalogue in the same search so a
    // trader can discover it without knowing the venue namespace. Keep the
    // namespace in the returned symbol: candles, live feeds and order routes
    // use it to select the correct provider.
    let deriv_matches = ::market_data::deriv::DERIV_INSTRUMENTS
        .iter()
        .filter_map(|instrument| {
            let symbol = if instrument.product == "forex-cfd" {
                format!("DERIV-FX:{}", instrument.symbol)
            } else {
                format!("DERIV:{}", instrument.symbol)
            };
            let base = instrument.symbol.to_ascii_uppercase();
            let code = instrument.code.to_ascii_uppercase();
            let matches = q.is_empty()
                || symbol.to_ascii_uppercase().contains(&q)
                || base.contains(&q)
                || code.contains(&q);
            matches.then_some(InstrumentResponse {
                symbol,
                base: instrument.symbol.to_string(),
                quote: "DERIV".to_string(),
                trading: true,
            })
        })
        .collect::<Vec<_>>();
    for instrument in deriv_matches {
        if !results
            .iter()
            .any(|row| row.symbol.eq_ignore_ascii_case(&instrument.symbol))
        {
            results.push(instrument);
        }
    }
    if q.is_empty() {
        // Reserve space in the default page for the second venue even when a
        // crypto exchange lists more than MAX_SEARCH_LIMIT instruments.
        results.sort_by(|a, b| {
            let a_deriv = a.symbol.starts_with("DERIV");
            let b_deriv = b.symbol.starts_with("DERIV");
            b_deriv.cmp(&a_deriv).then_with(|| a.symbol.cmp(&b.symbol))
        });
    } else {
        results.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    }
    results.truncate(limit);

    let venue_indexed = state.symbols.len();
    let static_indexed = ::market_data::deriv::DERIV_INSTRUMENTS.len();
    let indexed = venue_indexed + static_indexed;
    let fetched_at = state.symbols.fetched_at();

    Ok(Json(SearchResponse {
        query: q,
        results,
        indexed,
        fetched_at,
        stale: state.symbols.is_stale(crate::now_ns()),
        note: index_note(venue_indexed, static_indexed, fetched_at.is_some()),
    }))
}

/// What to say when the venue listing is missing or partial.
///
/// There are two catalogs now: the fetched crypto listing and Deriv's built-in
/// instruments. "Nothing to search" is only true when *both* are empty; with a
/// cold crypto index the search still sees Deriv, so the note must say what the
/// result is limited to rather than claim there is no catalog at all.
///
/// `None` when there is nothing to explain: a note on every healthy response is
/// noise, and noise is what makes a real warning invisible.
fn index_note(venue_indexed: usize, static_indexed: usize, fetched: bool) -> Option<String> {
    if fetched && venue_indexed > 0 {
        return None;
    }
    let scope = if venue_indexed == 0 && static_indexed == 0 {
        "the platform has nothing to search"
    } else if venue_indexed == 0 {
        "this search can only see the built-in instrument catalog"
    } else {
        "this search can only see the part of the listing already held"
    };
    Some(format!(
        "the live venue listing has not been fetched yet, so {scope} -- not because \
         the symbol does not exist. Charts still work: asking for a symbol fetches \
         its history directly."
    ))
}

/// Query parameters for `GET /symbols/{symbol}`.
#[derive(Debug, Deserialize)]
pub struct ValidateQuery {
    /// The instrument to check.
    pub symbol: String,
}

/// Response of `GET /symbols/validate`.
#[derive(Debug, Serialize)]
pub struct ValidateResponse {
    /// The symbol as the venue spells it.
    pub symbol: String,
    /// `tradable` | `not_trading` | `unknown` | `unknown_index`.
    pub status: &'static str,
    /// Whether a chart can be drawn for it.
    pub chartable: bool,
    /// Whether a bot may trade it.
    pub tradable: bool,
    /// A sentence a client can show, rather than a status code to decode.
    pub note: String,
}

/// `GET /symbols/validate`
///
/// The endpoint a client needs before it opens a chart: it separates "the venue
/// does not offer this", "the venue has halted it", and "we could not check".
/// Collapsing those into a 404 is how a transient network problem becomes a
/// message telling the user their symbol is misspelled.
pub async fn validate_symbol(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<ValidateQuery>,
) -> Result<Json<ValidateResponse>, ApiError> {
    state.symbols.refresh_if_stale(&state.backfill).await;

    let symbol = query.symbol.trim().to_uppercase();
    let check = state.symbols.lookup(&symbol);

    let (status, note) = match check {
        market_data::SymbolCheck::Tradable => (
            "tradable",
            format!("{symbol} is listed and the venue is accepting orders."),
        ),
        market_data::SymbolCheck::NotTrading => (
            "not_trading",
            format!(
                "{symbol} is listed but the venue is not currently trading it. Its history is \
                 still chartable; a bot must not be started on it."
            ),
        ),
        market_data::SymbolCheck::Unknown => {
            ("unknown", format!("the venue does not list {symbol}."))
        }
        market_data::SymbolCheck::UnknownIndex => (
            "unknown_index",
            format!(
                "the platform has not fetched the venue's instrument listing, so it cannot say \
                 whether {symbol} exists. This is the platform's own state, not a verdict on the \
                 symbol -- asking for its chart will fetch history directly."
            ),
        ),
    };

    Ok(Json(ValidateResponse {
        symbol,
        status,
        chartable: check.chartable(),
        tradable: check.tradable(),
        note,
    }))
}

/// `GET /symbols`
///
/// Reports the **watchlist**, with what the buffer already holds per symbol --
/// not the other way round. Market data is not persisted, so the buffer is
/// empty on a cold start, and a route that listed only what it had buffered
/// would answer `[]` on every fresh boot: the page would have no instrument to
/// ask for, and the buffer would never fill.
///
/// A symbol with nothing buffered still reports the standard ladder, at zero
/// bars with `coverage_note` saying so. Asking for it is answered from the
/// venue, so "zero buffered" is not "unavailable" -- and a client that cannot
/// tell those apart would grey out a chart it can perfectly well draw.
pub async fn symbols(State(state): State<AppState>) -> Result<Json<Vec<SymbolResponse>>, ApiError> {
    let history = state.bots.history();

    let mut names: Vec<String> = watchlist().to_vec();
    for buffered in history.symbols() {
        if !names.contains(&buffered) {
            names.push(buffered);
        }
    }
    // Deriv instruments, namespaced: the picker's Deriv section. The fetch
    // path (WindowService + the preview pools) resolves these ids already.
    for instrument in ::market_data::deriv::DERIV_INSTRUMENTS {
        let prefix = if instrument.product == "synthetic" {
            "DERIV"
        } else {
            "DERIV-FX"
        };
        names.push(format!("{prefix}:{}", instrument.symbol));
    }

    let mut out = Vec::new();
    for symbol in names {
        let mut timeframes = Vec::new();

        for timeframe in market_data::STANDARD_TIMEFRAMES {
            let series = history.series(&symbol, timeframe);
            let Some((first, last)) = series.earliest().zip(series.newest()) else {
                // Not buffered. Still offered: `/candles` fetches it.
                timeframes.push(TimeframeCoverageResponse {
                    timeframe: timeframe.to_string(),
                    candles: 0,
                    first: 0,
                    last: 0,
                    expected: None,
                    missing: None,
                });
                continue;
            };
            let width = timeframe.nanos().max(1);
            let expected = (last - first) / width + 1;
            let missing = expected - series.len() as i64;
            timeframes.push(TimeframeCoverageResponse {
                timeframe: timeframe.to_string(),
                candles: series.len() as i64,
                first,
                last,
                expected: Some(expected),
                missing: Some(missing.max(0)),
            });
        }

        // Whether anything is buffered is a question about **closed** bars, not
        // about whether the series exists. The recorder calls `record_forming`
        // the moment the feed starts, which registers all six resolutions while
        // every one of them still holds nothing -- so asking "are any series
        // registered?" answers `true` on a cold start and the note below never
        // appeared on a live boot at all, only in tests that seeded nothing.
        let closed: i64 = timeframes.iter().map(|frame| frame.candles).sum();

        out.push(SymbolResponse {
            coverage_note: (closed == 0).then(|| {
                format!(
                    "nothing is buffered for {symbol} yet. It is still chartable: asking for it \
                     starts its feed and fetches history from the venue."
                )
            }),
            symbol,
            timeframes,
        });
    }

    Ok(Json(out))
}

// ---------------------------------------------------------------------------
// GET /orderbook -- the newest stored snapshot
// ---------------------------------------------------------------------------

/// Query parameters for `GET /orderbook`.
#[derive(Debug, Deserialize)]
pub struct OrderBookQuery {
    /// Instrument, e.g. `BTCUSDT`.
    pub symbol: String,
}

/// One side of the book.
#[derive(Debug, Serialize)]
pub struct LevelResponse {
    /// Price of this level.
    pub price: f64,
    /// Resting quantity.
    pub quantity: f64,
}

/// The newest snapshot, as a client sees it.
#[derive(Debug, Serialize)]
pub struct OrderBookResponse {
    /// The instrument.
    pub symbol: String,
    /// Snapshot time, unix nanoseconds.
    pub timestamp: i64,
    /// Bids, best first.
    pub bids: Vec<LevelResponse>,
    /// Asks, best first.
    pub asks: Vec<LevelResponse>,
    /// Best ask minus best bid, when the snapshot has both sides.
    ///
    /// `null` rather than `0.0` for a one-sided book: zero reads as a perfectly
    /// tight market, which is the opposite of what a missing side means.
    pub spread: Option<f64>,
}

/// `GET /orderbook`
///
/// This is the **REST** view of the live book: the newest snapshot the feed has
/// published, held in memory. It is not read from Postgres, which no longer
/// holds market data at all -- so this answers with the book as it is *now*
/// rather than the last snapshot a pump happened to write. The streaming ladder
/// is `/ws/orderbook/{symbol}`.
///
/// # Errors
/// 404 when no book has arrived for the symbol yet.
pub async fn orderbook(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<OrderBookQuery>,
) -> Result<Json<OrderBookResponse>, ApiError> {
    let symbol = query.symbol.to_uppercase();
    state.bots.ensure_feed_for(&symbol);
    state.bots.touch_feed(&symbol);

    let Some(snapshot) = state.bots.live().book(&symbol) else {
        // An empty book would read as "no liquidity", which is a different and
        // much more alarming claim than "no book has arrived yet".
        return Err(ApiError::coded(
            axum::http::StatusCode::NOT_FOUND,
            "NO_ORDERBOOK_DATA",
            format!(
                "no order-book snapshot has arrived for {symbol}. Depth comes from the live \
                 feed: asking for a symbol starts its feed, and the first snapshot lands a \
                 second or two later -- so retry once before concluding anything."
            ),
        ));
    };

    let spread = db::market::best_bid_ask(&snapshot).map(|(bid, ask)| ask.price - bid.price);

    Ok(Json(OrderBookResponse {
        symbol: snapshot.symbol,
        timestamp: snapshot.timestamp,
        bids: snapshot
            .bids
            .into_iter()
            .map(|level| LevelResponse {
                price: level.price,
                quantity: level.quantity,
            })
            .collect(),
        asks: snapshot
            .asks
            .into_iter()
            .map(|level| LevelResponse {
                price: level.price,
                quantity: level.quantity,
            })
            .collect(),
        spread,
    }))
}
