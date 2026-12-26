//! The Concept Registry's public surface.
//!
//! Two routes, both read projections (nothing here mutates state):
//!
//! - `GET /concepts` — the catalog: every registered concept with its
//!   library, version, parameters, and data declaration. With `?symbol=` the
//!   per-concept availability on that instrument rides along (the channel
//!   rule), so the chart's explorer can grey out what cannot run instead of
//!   letting the trader click something that will never detect.
//! - `GET /concept-events` — the live event stream wrapped in the contract:
//!   the same events `/events` serves, projected through the registry so the
//!   chart, the thesis agent, and the skills read one shape.

use axum::extract::{Query, State};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::AppState;

/// `/concepts` query: the optional instrument for availability.
#[derive(Debug, Deserialize)]
pub struct ConceptsQuery {
    /// The instrument to compute availability against (bare = binance:spot).
    pub symbol: Option<String>,
}

/// One concept as the catalog serves it.
#[derive(Debug, Serialize)]
pub struct ConceptEntry {
    /// The catalog id.
    pub id: &'static str,
    /// The variant version.
    pub version: &'static str,
    /// Its library.
    pub library: market_data::concepts::Library,
    /// The display name.
    pub name: &'static str,
    /// The one-sentence definition.
    pub description: &'static str,
    /// The variant's parameters.
    pub parameters: &'static [market_data::concepts::ConceptParam],
    /// The channels it requires, as readable names.
    pub required_channels: Vec<&'static str>,
    /// Whether it can run on the queried symbol (absent without `?symbol=`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available: Option<bool>,
    /// Whether it renders as an indicator sub-pane (the shell fetches its
    /// series and the engine positions it).
    pub pane: bool,
    /// Whether it renders as overlay lines on the price plot.
    pub overlay: bool,
}

/// `GET /concepts`: the catalog.
pub async fn concepts(
    State(_state): State<AppState>,
    Query(query): Query<ConceptsQuery>,
) -> Result<Json<Vec<ConceptEntry>>, ApiError> {
    let available: Option<Vec<&'static str>> = query.symbol.as_deref().map(|symbol| {
        market_data::concepts::available_for(symbol)
            .into_iter()
            .map(|c| c.id)
            .collect()
    });
    let entries = market_data::concepts::concept_registry()
        .iter()
        .map(|c| ConceptEntry {
            id: c.id,
            version: c.version,
            library: c.library,
            name: c.name,
            description: c.description,
            parameters: c.parameters,
            required_channels: c.required_channels.names(),
            available: available.as_ref().map(|ids| ids.contains(&c.id)),
            pane: c.pane,
            overlay: c.overlay,
        })
        .collect();
    Ok(Json(entries))
}

/// `/concept-events` query.
#[derive(Debug, Deserialize)]
pub struct ConceptEventsQuery {
    /// The instrument (required).
    pub symbol: String,
    /// Cursor: only events at or after this nanosecond open time.
    pub since: Option<i64>,
}

/// The wrapped stream.
#[derive(Debug, Serialize)]
pub struct ConceptEventsResponse {
    /// The symbol served.
    pub symbol: String,
    /// The events, in the contract shape, chronological.
    pub events: Vec<market_data::concepts::ConceptEvent>,
}

/// Query for the multi-timeframe Alchemist chart study.
#[derive(Debug, Deserialize)]
pub struct AlchemistQuery {
    pub symbol: String,
    pub timeframe: Option<String>,
}

/// Shared closed-candle analysis, with unavailable sources reported explicitly.
#[derive(Debug, Serialize)]
pub struct AlchemistResponse {
    pub analysis: analytics_core::alchemist::Analysis,
    pub as_of_ns: i64,
    pub unavailable: Vec<String>,
}

/// Scan the source timeframes used by the chart and strategy.
pub async fn alchemist_scan(
    State(state): State<AppState>,
    Query(query): Query<AlchemistQuery>,
) -> Result<Json<AlchemistResponse>, ApiError> {
    use analytics_core::types::Timeframe;
    let symbol = query.symbol.trim().to_uppercase();
    if symbol.is_empty() {
        return Err(ApiError::bad_request("SYMBOL_REQUIRED", "symbol is required"));
    }
    let mut tfs = vec![Timeframe::W1, Timeframe::D1, Timeframe::H4, Timeframe::H2,
        Timeframe::H1, Timeframe::M30, Timeframe::M15];
    if let Some(raw) = query.timeframe {
        let tf: Timeframe = raw.parse().map_err(|_| ApiError::bad_request("TIMEFRAME_UNKNOWN", raw))?;
        if !tfs.contains(&tf) { tfs.push(tf); }
    }
    let now = crate::now_ns();
    let mut series = Vec::new();
    let mut unavailable = Vec::new();
    // Keep the number of concurrent upstream requests bounded.
    for batch in tfs.chunks(4) {
        let mut tasks = tokio::task::JoinSet::new();
        for &tf in batch {
            let windows = state.windows.clone();
            let symbol = symbol.clone();
            tasks.spawn(async move {
                let result = windows.candles_capped(&symbol, tf, now.saturating_sub(500 * tf.nanos()), now, 500).await;
                (tf, result.map(|w| w.candles).ok())
            });
        }
        while let Some(result) = tasks.join_next().await {
            if let Ok((tf, Some(candles))) = result {
                if !candles.is_empty() { series.push((tf, candles)); continue; }
                unavailable.push(tf.to_string());
            } else if let Ok((tf, None)) = result {
                unavailable.push(tf.to_string());
            }
        }
    }
    if series.is_empty() {
        return Err(ApiError::unavailable(format!("no Alchemist candle data for {symbol}")));
    }
    series.sort_by_key(|(tf, _)| std::cmp::Reverse(tf.nanos()));
    let analysis = tokio::task::spawn_blocking(move || analytics_core::alchemist::analyze(&series, now))
        .await.map_err(|e| ApiError::unavailable(format!("Alchemist analysis failed: {e}")))?;
    Ok(Json(AlchemistResponse { analysis, as_of_ns: now, unavailable }))
}

/// Query for the multi-timeframe APA chart study.
#[derive(Debug, Deserialize)]
pub struct APAQuery {
    pub symbol: String,
    pub timeframe: Option<String>,
}

/// Shared closed-candle analysis, with unavailable sources reported explicitly.
#[derive(Debug, Serialize)]
pub struct APAResponse {
    pub analysis: analytics_core::apa::Analysis,
    pub as_of_ns: i64,
    pub unavailable: Vec<String>,
}

/// Scan the source timeframes used by the chart and strategy.
pub async fn apa_scan(
    State(state): State<AppState>,
    Query(query): Query<APAQuery>,
) -> Result<Json<APAResponse>, ApiError> {
    use analytics_core::types::Timeframe;
    let symbol = query.symbol.trim().to_uppercase();
    if symbol.is_empty() {
        return Err(ApiError::bad_request("SYMBOL_REQUIRED", "symbol is required"));
    }
    let mut tfs = analytics_core::apa::SOURCE_TIMEFRAMES.to_vec();
    if let Some(raw) = query.timeframe {
        let tf: Timeframe = raw.parse().map_err(|_| ApiError::bad_request("TIMEFRAME_UNKNOWN", raw))?;
        if !tfs.contains(&tf) { tfs.push(tf); }
    }
    let now = crate::now_ns();
    let mut series = Vec::new();
    let mut unavailable = Vec::new();
    // Keep the number of concurrent upstream requests bounded.
    for batch in tfs.chunks(4) {
        let mut tasks = tokio::task::JoinSet::new();
        for &tf in batch {
            let windows = state.windows.clone();
            let symbol = symbol.clone();
            tasks.spawn(async move {
                let result = windows.candles_capped(&symbol, tf, now.saturating_sub(500 * tf.nanos()), now, 500).await;
                (tf, result.map(|w| w.candles).ok())
            });
        }
        while let Some(result) = tasks.join_next().await {
            if let Ok((tf, Some(candles))) = result {
                if !candles.is_empty() { series.push((tf, candles)); continue; }
                unavailable.push(tf.to_string());
            } else if let Ok((tf, None)) = result {
                unavailable.push(tf.to_string());
            }
        }
    }
    if series.is_empty() {
        return Err(ApiError::unavailable(format!("no APA candle data for {symbol}")));
    }
    series.sort_by_key(|(tf, _)| std::cmp::Reverse(tf.nanos()));
    let analysis = tokio::task::spawn_blocking(move || analytics_core::apa::analyze(&series, now))
        .await.map_err(|e| ApiError::unavailable(format!("APA analysis failed: {e}")))?;
    Ok(Json(APAResponse { analysis, as_of_ns: now, unavailable }))
}

/// Query for the Flipping Markets multi-timeframe chart study.
#[derive(Debug, Deserialize)]
pub struct FlippingMarketsQuery { pub symbol: String, pub timeframe: Option<String> }

/// Analysis and unavailable requested/source timeframes.
#[derive(Debug, Serialize)]
pub struct FlippingMarketsResponse { pub analysis: analytics_core::flipping_markets::Analysis, pub as_of_ns: i64, pub unavailable: Vec<String> }

/// Scan H4, M15, M5 and M1 closed candles for the book's multi-timeframe plan.
pub async fn flipping_markets_scan(State(state): State<AppState>, Query(query): Query<FlippingMarketsQuery>) -> Result<Json<FlippingMarketsResponse>, ApiError> {
    use analytics_core::types::Timeframe;
    let symbol = query.symbol.trim().to_uppercase();
    if symbol.is_empty() { return Err(ApiError::bad_request("SYMBOL_REQUIRED", "symbol is required")); }
    let mut tfs = vec![Timeframe::H4, Timeframe::M15, Timeframe::M5, Timeframe::M1];
    if let Some(raw) = query.timeframe { let tf: Timeframe = raw.parse().map_err(|_| ApiError::bad_request("TIMEFRAME_UNKNOWN", raw))?; if !tfs.contains(&tf) { tfs.push(tf); } }
    let now = crate::now_ns(); let mut series = Vec::new(); let mut unavailable = Vec::new();
    for batch in tfs.chunks(4) {
        let mut tasks = tokio::task::JoinSet::new();
        for &tf in batch { let windows=state.windows.clone(); let symbol=symbol.clone(); tasks.spawn(async move { let result=windows.candles_capped(&symbol,tf,now.saturating_sub(500*tf.nanos()),now,500).await; (tf,result.map(|w|w.candles).ok()) }); }
        while let Some(result)=tasks.join_next().await { if let Ok((tf,Some(candles)))=result { if candles.is_empty(){unavailable.push(tf.to_string())}else{series.push((tf,candles));} } else if let Ok((tf,None))=result { unavailable.push(tf.to_string()); } }
    }
    if series.is_empty(){return Err(ApiError::unavailable(format!("no Flipping Markets candle data for {symbol}")));}
    let analysis=tokio::task::spawn_blocking(move||analytics_core::flipping_markets::analyze(&series,now)).await.map_err(|e|ApiError::unavailable(format!("Flipping Markets analysis failed: {e}")))?;
    Ok(Json(FlippingMarketsResponse{analysis,as_of_ns:now,unavailable}))
}

/// `GET /concept-events`: the live stream in the contract shape.
pub async fn concept_events(
    State(state): State<AppState>,
    Query(query): Query<ConceptEventsQuery>,
) -> Result<Json<ConceptEventsResponse>, ApiError> {
    let symbol = query.symbol.to_uppercase();
    let lane = state.events.watch(&symbol, state.bots.history());
    let events = lane
        .since(query.since)
        .iter()
        .filter_map(market_data::concepts::as_concept_event)
        .collect();
    Ok(Json(ConceptEventsResponse { symbol, events }))
}

/// `/concept-events/smt` query: a pair scan for SMT divergence.
#[derive(Debug, Deserialize)]
pub struct SmtQuery {
    /// Symbol A (the chart's instrument).
    pub symbol_a: String,
    /// Symbol B (the correlated market).
    pub symbol_b: String,
    /// The timeframe (required).
    pub timeframe: String,
    /// How many bars to compare (default 400).
    pub limit: Option<usize>,
}

/// `GET /concept-events/smt`: the pair scan.
///
/// SMT is a PAIR concept by construction -- it lives outside the per-symbol
/// engine stream, evaluated here over both series' swing structure. The
/// events carry A's divergent level (the chart's own price) with B's level
/// as the evidence of non-confirmation.
pub async fn smt(
    State(state): State<AppState>,
    Query(query): Query<SmtQuery>,
) -> Result<Json<ConceptEventsResponse>, ApiError> {
    let symbol_a = query.symbol_a.to_uppercase();
    let symbol_b = query.symbol_b.to_uppercase();
    let tf: analytics_core::types::Timeframe = query.timeframe.parse().map_err(|_| {
        ApiError::bad_request(
            "TIMEFRAME_UNKNOWN",
            format!(
                "`{}` is not a timeframe this platform serves",
                query.timeframe
            ),
        )
    })?;
    let limit = query.limit.unwrap_or(400).clamp(60, 1000);
    let to_ns = crate::now_ns();
    let from_ns = to_ns - limit as i64 * tf.nanos();
    let a = state
        .windows
        .candles_capped(&symbol_a, tf, from_ns, to_ns, limit)
        .await
        .map_err(|e| ApiError::unavailable(format!("no candles for {symbol_a}: {e}")))?
        .candles;
    let b = state
        .windows
        .candles_capped(&symbol_b, tf, from_ns, to_ns, limit)
        .await
        .map_err(|e| ApiError::unavailable(format!("no candles for {symbol_b}: {e}")))?
        .candles;
    let divergences = analytics_core::smt::detect_smt(&a, &b, 3);
    let events = divergences
        .iter()
        .map(|d| market_data::concepts::ConceptEvent {
            concept_id: "smc.smt_divergence".to_string(),
            concept_version: "1.0.0".to_string(),
            symbol: symbol_a.clone(),
            timeframe: query.timeframe.clone(),
            direction: match d.direction {
                analytics_core::types::Side::Buy => market_data::concepts::Direction::Bullish,
                analytics_core::types::Side::Sell => market_data::concepts::Direction::Bearish,
            },
            status: market_data::concepts::ConceptStatus::Confirmed,
            event_time_ns: d.bar_time,
            price_level: Some(d.a_level),
            zone_low: None,
            zone_high: None,
            evidence: serde_json::json!({
                "correlated_symbol": symbol_b,
                "a_prior_level": d.a_prior_level,
                "b_level": d.b_level,
                "b_prior_level": d.b_prior_level,
                "reading": "A swept the swing B did not confirm",
            }),
            bars: (d.prior_time, d.newest_time),
        })
        .collect();
    Ok(Json(ConceptEventsResponse {
        symbol: symbol_a,
        events,
    }))
}

/// `/concept-events/scan` query: a full replay over the chart's own candles.
#[derive(Debug, Deserialize)]
pub struct ScanQuery {
    /// The instrument (required).
    pub symbol: String,
    /// The chart's timeframe (required: events are per-resolution).
    pub timeframe: String,
    /// How many bars to scan (default 500, capped at 1000).
    pub limit: Option<usize>,
    /// Per-concept parameter overrides, as JSON:
    /// `{"smc.bos":{"swing_lookback":5}}`. Omitted means every concept runs
    /// its declared default. Each concept detects under its own set -- one
    /// concept's lookback does not move another's.
    pub params: Option<String>,
    /// Pinned detector versions, as JSON: `{"smc.bos":"1.0.0"}`.
    pub versions: Option<String>,
}

/// Parse and validate the scan's per-concept overrides. The catalog's own
/// declarations are the gate: an unknown concept, an unknown name, or a value
/// outside its range is a 400, never a silently different detector.
fn parse_param_overrides(
    raw: Option<&str>,
    versions: &std::collections::HashMap<String, String>,
) -> Result<market_data::composer::ParameterMap, ApiError> {
    let Some(raw) = raw else {
        return Ok(market_data::composer::ParameterMap::new());
    };
    let parsed: market_data::composer::ParameterMap = serde_json::from_str(raw).map_err(|e| {
        ApiError::bad_request(
            "PARAMS_INVALID",
            format!("`params` must be a JSON object of concept -> {{name: number}}: {e}"),
        )
    })?;
    if let Some(error) = market_data::composer::validate_parameters_for_versions(&parsed, versions)
        .into_iter()
        .next()
    {
        return Err(ApiError::bad_request(
            "PARAMS_INVALID",
            format!("{}: {}", error.path, error.message),
        ));
    }
    // Series parameters affect `/indicator-series` only for now. The event
    // replay has no matching EventConfig fields, so accepting them here would
    // make the scan silently display events from the registry defaults.
    for (concept_id, values) in &parsed {
        if values.is_empty() {
            continue;
        }
        let spec = versions
            .get(concept_id)
            .and_then(|version| market_data::concepts::concept_version(concept_id, version))
            .or_else(|| {
                if versions.contains_key(concept_id) {
                    None
                } else {
                    market_data::concepts::concept(concept_id)
                }
            });
        if spec.is_some_and(|spec| spec.pane || spec.overlay) {
            return Err(ApiError::bad_request(
                "PARAMS_INVALID",
                format!(
                    "`{concept_id}` series parameters belong on `/indicator-series`, not event scans"
                ),
            ));
        }
    }
    Ok(parsed)
}

/// `GET /concept-events/scan`: the explorer's backscan.
///
/// The live lane (`/concept-events`) only knows what the watcher recorded
/// SINCE it started watching -- a chart that opens on 500 candles of history
/// would show nothing until new bars closed. This route replays detection
/// over the chart's own window (the composer backtest's mechanism), so a
/// toggled concept renders across the candles already on screen.
pub async fn scan(
    State(state): State<AppState>,
    Query(query): Query<ScanQuery>,
) -> Result<Json<ConceptEventsResponse>, ApiError> {
    let versions: std::collections::HashMap<String, String> = if let Some(raw) =
        query.versions.as_deref()
    {
        let versions: std::collections::HashMap<String, String> = serde_json::from_str(raw)
            .map_err(|error| {
                ApiError::bad_request(
                    "CONCEPT_VERSION_INVALID",
                    format!("`versions` must be a JSON object of concept id to version: {error}"),
                )
            })?;
        for (id, version) in &versions {
            if market_data::concepts::concept_version(id, version).is_none() {
                return Err(ApiError::bad_request(
                    "CONCEPT_VERSION_UNAVAILABLE",
                    format!(
                        "{id} version {version} is not present in the current or archived concept registry"
                    ),
                ));
            }
        }
        versions
    } else {
        std::collections::HashMap::new()
    };
    let symbol = query.symbol.to_uppercase();
    let tf: analytics_core::types::Timeframe = query.timeframe.parse().map_err(|_| {
        ApiError::bad_request(
            "TIMEFRAME_UNKNOWN",
            format!(
                "`{}` is not a timeframe this platform serves",
                query.timeframe
            ),
        )
    })?;
    let limit = query.limit.unwrap_or(500).clamp(50, 1000);
    let parameters = parse_param_overrides(query.params.as_deref(), &versions)?;
    let pinned: Vec<(String, String)> = market_data::concepts::concept_registry()
        .iter()
        .map(|spec| {
            (
                spec.id.to_string(),
                versions
                    .get(spec.id)
                    .cloned()
                    .unwrap_or_else(|| spec.version.to_string()),
            )
        })
        .collect();
    let plan = market_data::composer::DetectionPlan::for_versioned_concepts(&parameters, &pinned)
        .map_err(|reason| ApiError::bad_request("CONCEPT_VERSION_UNAVAILABLE", reason))?;
    let to_ns = crate::now_ns();
    let from_ns = to_ns - limit as i64 * tf.nanos();
    let window = state
        .windows
        .candles_capped(&symbol, tf, from_ns, to_ns, limit)
        .await
        .map_err(|e| ApiError::unavailable(format!("no candles for {symbol}: {e}")))?;
    let candles = window.candles;
    let mut events: Vec<market_data::concepts::ConceptEvent> = Vec::new();
    // The replay: per bar, detect on the trailing window, keep only the
    // events that bar itself produced (the engine's own replay rule).
    // Replay only bars whose full interval has closed. The venue may include
    // its currently-forming Binance kline in the REST response; CRT's sweep
    // reclaim is a confirmed-close condition and must not appear/disappear
    // intrabar in the chart backscan.
    let closed_len = candles
        .iter()
        .take_while(|candle| candle.open_time.saturating_add(tf.nanos()) <= to_ns)
        .count();
    // Run from the first possible pattern bar. Individual detectors enforce
    // their own lookback requirements; CRT only needs the previous candle.
    for bar in 1..closed_len {
        events.extend(
            plan.detect(&candles[..=bar], &symbol)
                .into_iter()
                .filter(|e| e.event_time_ns == candles[bar].open_time),
        );
    }
    // A release is a clock fact, not a bar replay: merge the macro store's
    // releases inside the same window so the econ concepts draw their
    // `time_line` where a countdown alone used to be all there was.
    events.extend(crate::econ_routes::concept_events(
        &state.econ,
        &query.timeframe,
        from_ns,
        to_ns,
    ));
    // Bounded PER CONCEPT, not globally: a dense family (a fib ladder emits
    // per bar) would otherwise push every sparse family (an RSI cross fires
    // a dozen times in 500 bars) out of the newest-N window entirely, and an
    // attached indicator would show no history exactly where it has some.
    let mut per_concept: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut kept: Vec<market_data::concepts::ConceptEvent> = Vec::new();
    for e in events.into_iter().rev() {
        let count = per_concept.entry(e.concept_id.clone()).or_insert(0);
        if *count < 50 {
            *count += 1;
            kept.push(e);
        }
    }
    kept.reverse();
    Ok(Json(ConceptEventsResponse {
        symbol,
        events: kept,
    }))
}

/// `/indicator-series` query: one pane concept's series over the chart's
/// own candles.
#[derive(Debug, Deserialize)]
pub struct IndicatorSeriesQuery {
    /// The instrument (required).
    pub symbol: String,
    /// The chart's timeframe (required).
    pub timeframe: String,
    /// The pane concept (`indicators.rsi` and friends; required).
    pub concept: String,
    /// Optional pinned registry version; a stale revision is refused.
    pub version: Option<String>,
    /// The second instrument, for the pairs concept only.
    pub symbol2: Option<String>,
    /// How many bars to compute over (default 500, capped at 1000).
    pub limit: Option<usize>,
    /// The concept's parameter overrides, as JSON: `{"period": 9}`.
    /// Omitted values use the registered defaults.
    pub params: Option<String>,
}

fn parse_indicator_series_parameters(
    concept: &str,
    version: &str,
    raw: Option<&str>,
) -> Result<std::collections::HashMap<String, f64>, ApiError> {
    let Some(raw) = raw else {
        return Ok(std::collections::HashMap::new());
    };
    let params: std::collections::HashMap<String, f64> =
        serde_json::from_str(raw).map_err(|e| {
            ApiError::bad_request(
                "PARAMS_INVALID",
                format!("`params` must be a JSON object of parameter names to numbers: {e}"),
            )
        })?;
    let mut all = market_data::composer::ParameterMap::new();
    all.insert(concept.to_owned(), params.clone());
    let versions = std::collections::HashMap::from([(concept.to_owned(), version.to_owned())]);
    if let Some(error) = market_data::composer::validate_parameters_for_versions(&all, &versions)
        .into_iter()
        .next()
    {
        return Err(ApiError::bad_request(
            "PARAMS_INVALID",
            format!("{}: {}", error.path, error.message),
        ));
    }
    for (name, value) in &params {
        let is_period = name == "period" || name == "smooth" || name.ends_with("_period");
        if is_period && value.fract() != 0.0 {
            return Err(ApiError::bad_request(
                "PARAMS_INVALID",
                format!("parameters.{concept}.{name} must be a whole number"),
            ));
        }
    }
    let number = |name: &str, default: f64| params.get(name).copied().unwrap_or(default);
    let ordered = match concept {
        "indicators.macd" => Some(("fast_period", 12.0, "slow_period", 26.0)),
        "indicators.ema" | "indicators.sma" => Some(("fast_period", 20.0, "medium_period", 50.0)),
        _ => None,
    };
    if let Some((left, left_default, right, right_default)) = ordered {
        if number(left, left_default) >= number(right, right_default) {
            return Err(ApiError::bad_request(
                "PARAMS_INVALID",
                format!("parameters.{concept}.{left} must be less than {right}"),
            ));
        }
        if concept != "indicators.macd"
            && number(right, right_default) >= number("slow_period", 200.0)
        {
            return Err(ApiError::bad_request(
                "PARAMS_INVALID",
                format!("parameters.{concept}.{right} must be less than slow_period"),
            ));
        }
    }
    if concept == "indicators.macd" && number("slow_period", 26.0) <= number("signal_period", 9.0) {
        return Err(ApiError::bad_request(
            "PARAMS_INVALID",
            "parameters.indicators.macd.slow_period must exceed signal_period",
        ));
    }
    Ok(params)
}

/// The series response: the spec the engine's generic series pane consumes,
/// plus the bars' open times so the shell aligns by timestamp and a mid-
/// flight bar close can never shift a line off its candle.
#[derive(Debug, Serialize)]
pub struct IndicatorSeriesResponse {
    /// The instrument.
    pub symbol: String,
    /// One open time per bar the values index into, oldest first.
    pub times: Vec<i64>,
    /// The pane spec (engine `SubPaneSpec::Series` field-for-field).
    pub spec: analytics_core::indicator_series::IndicatorSeries,
    /// Broker-aware retracement bands for the chart's native zone renderer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zones: Vec<chart_engine::indicator::IndicatorZone>,
    /// Provider-specific calculation provenance for broker-aware measurements.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<IndicatorProvenance>,
}

/// `/quote-profile`: bounded Deriv quote observations for chart profiling.
#[derive(Debug, Deserialize)]
pub struct QuoteProfileQuery {
    /// Namespaced Deriv symbol.
    pub symbol: String,
    /// Chart timeframe; determines the candle window whose quote history is requested.
    pub timeframe: String,
    /// Requested candle-window size, capped to limit provider traffic.
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct QuoteProfileResponse {
    pub symbol: String,
    pub points: Vec<chart_engine::scene::ProfileQuote>,
    pub truncated: bool,
}

/// Fetch actual quote prices (not trades) to build a Deriv quote-activity profile.
pub async fn quote_profile(
    State(state): State<AppState>,
    Query(query): Query<QuoteProfileQuery>,
) -> Result<Json<QuoteProfileResponse>, ApiError> {
    let symbol = query.symbol.to_uppercase();
    let code = market_data::deriv::code_for_namespaced(&symbol).ok_or_else(|| {
        ApiError::bad_request(
            "QUOTE_PROFILE_VENUE",
            "quote-activity profiles are available only for registered Deriv symbols",
        )
    })?;
    let tf: analytics_core::types::Timeframe = query.timeframe.parse().map_err(|_| {
        ApiError::bad_request(
            "TIMEFRAME_UNKNOWN",
            format!(
                "`{}` is not a timeframe this platform serves",
                query.timeframe
            ),
        )
    })?;
    let limit = query.limit.unwrap_or(500).clamp(50, 1000);
    let to_ns = crate::now_ns();
    let from_ns = to_ns - limit as i64 * tf.nanos();
    let window = state
        .windows
        .candles_capped(&symbol, tf, from_ns, to_ns, limit)
        .await
        .map_err(|e| ApiError::unavailable(format!("no candles for {symbol}: {e}")))?;
    let Some(first) = window.candles.first() else {
        return Ok(Json(QuoteProfileResponse {
            symbol,
            points: Vec::new(),
            truncated: false,
        }));
    };
    let Some(last) = window.candles.last() else {
        return Ok(Json(QuoteProfileResponse {
            symbol,
            points: Vec::new(),
            truncated: false,
        }));
    };
    let from = first.open_time;
    let to = last.open_time.saturating_add(tf.nanos());
    let observations = market_data::deriv::DerivClient::from_env()
        .quote_history(code, from, to, 5000)
        .await
        .map_err(|error| {
            ApiError::unavailable(format!("Deriv quote history unavailable: {error}"))
        })?;
    let truncated = observations.len() >= 5000;
    let points = observations
        .into_iter()
        .map(|(time, price)| chart_engine::scene::ProfileQuote { time, price })
        .collect();
    Ok(Json(QuoteProfileResponse {
        symbol,
        points,
        truncated,
    }))
}

/// States what the pane measured and which data supported it.
#[derive(Debug, Serialize)]
pub struct IndicatorProvenance {
    pub mode: String,
    pub data_basis: Vec<String>,
    pub status: String,
    pub note: String,
    pub options_gex: bool,
    /// Actual source timestamps by plotted line. Sparse API values are carried
    /// onto bars for drawing, so the bar time alone would overstate freshness.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub line_observed_at_ns: std::collections::BTreeMap<String, i64>,
}

/// `GET /indicator-series`: a pane concept's measurements, computed by
/// analytics-core over the same window the chart draws.
pub async fn indicator_series(
    State(state): State<AppState>,
    Query(query): Query<IndicatorSeriesQuery>,
) -> Result<Json<IndicatorSeriesResponse>, ApiError> {
    let symbol = query.symbol.to_uppercase();
    let tf: analytics_core::types::Timeframe = query.timeframe.parse().map_err(|_| {
        ApiError::bad_request(
            "TIMEFRAME_UNKNOWN",
            format!(
                "`{}` is not a timeframe this platform serves",
                query.timeframe
            ),
        )
    })?;
    // The concept must be a registered pane concept: an unregistered id is a
    /// client bug, and a non-pane id is a category error, both 400s.
    let version = query.version.as_deref().unwrap_or_else(|| {
        market_data::concepts::concept(&query.concept).map_or("", |c| c.version)
    });
    let spec_entry = market_data::concepts::concept_version(&query.concept, version).ok_or_else(|| {
            ApiError::bad_request(
                "CONCEPT_VERSION_UNAVAILABLE",
                format!("{} version {version} is not present in the current or archived concept registry", query.concept),
            )
        })?;
    if !spec_entry.pane && !spec_entry.overlay {
        return Err(ApiError::bad_request(
            "CONCEPT_NOT_A_PANE",
            format!("`{}` has no indicator series", query.concept),
        ));
    }
    let parameters = parse_indicator_series_parameters(
        &query.concept,
        spec_entry.version,
        query.params.as_deref(),
    )?;
    let limit = query.limit.unwrap_or(500).clamp(50, 1000);
    let to_ns = crate::now_ns();
    let from_ns = to_ns - limit as i64 * tf.nanos();
    let window = state
        .windows
        .candles_capped(&symbol, tf, from_ns, to_ns, limit)
        .await
        .map_err(|e| ApiError::unavailable(format!("no candles for {symbol}: {e}")))?;
    let candles = window.candles;
    // The pairs concept is the one two-instrument case: fetch the second
    // series, align by open_time, and the spread z-score IS the pane. The
    // mean-reversion gate rides in the line's own name -- a pair that does
    // not mean-revert is two prices, and the label says so.
    if query.concept == "indicators.pairs" {
        let symbol2 = query
            .symbol2
            .as_deref()
            .ok_or_else(|| {
                ApiError::bad_request("PAIR_INCOMPLETE", "the pairs concept needs `symbol2`")
            })?
            .to_uppercase();
        let window2 = state
            .windows
            .candles_capped(&symbol2, tf, from_ns, to_ns, limit)
            .await
            .map_err(|e| ApiError::unavailable(format!("no candles for {symbol2}: {e}")))?;
        let candles2 = window2.candles;
        // Align by open_time: only bars BOTH instruments printed.
        let times2: std::collections::BTreeMap<i64, f64> =
            candles2.iter().map(|c| (c.open_time, c.close)).collect();
        let mut times = Vec::new();
        let mut a = Vec::new();
        let mut b = Vec::new();
        for c in &candles {
            if let Some(close2) = times2.get(&c.open_time) {
                times.push(c.open_time);
                a.push(c.close);
                b.push(*close2);
            }
        }
        if a.len() < 80 {
            return Err(ApiError::unavailable(format!(
                "only {} shared bars for {symbol}/{symbol2}",
                a.len()
            )));
        }
        let (z_line, _spread, gate) = analytics_core::indicators::quant::pair_spread(&a, &b, 60);
        let spec = analytics_core::indicator_series::pair_series(
            &z_line,
            gate,
            format!("{symbol}/{symbol2} spread"),
        );
        return Ok(Json(IndicatorSeriesResponse {
            symbol,
            times,
            spec,
            zones: Vec::new(),
            provenance: None,
        }));
    }
    if query.concept == "market_structure.broker_convexity" {
        let lookback = parameters
            .get("lookback_period")
            .copied()
            .unwrap_or(20.0)
            .round() as usize;
        let venue = market_data::broker::VenueSymbol::parse(&symbol);
        let times = candles.iter().map(|c| c.open_time).collect();
        let mut line_observed_at_ns = std::collections::BTreeMap::new();
        let (spec, provenance) = if venue.broker == "deriv" {
            if let Some(latest) = candles.last().map(|c| c.open_time) {
                line_observed_at_ns.insert("Return curvature z-score".into(), latest);
                line_observed_at_ns.insert("Return impulse z-score".into(), latest);
            }
            (
                analytics_core::indicator_series::price_path_curvature_series(
                    &candles,
                    lookback,
                    "Deriv quote-path curvature · not options GEX",
                ),
                IndicatorProvenance {
                    mode: "deriv_quote_path_curvature".into(),
                    data_basis: vec!["tick-derived candles".into()],
                    status: if candles.len() >= lookback { "ready" } else { "warming_up" }.into(),
                    note: "Deriv provides quote ticks without trade size, aggressor side, or an order book in this integration. This measures price-path curvature only.".into(),
                    options_gex: false,
                    line_observed_at_ns: line_observed_at_ns.clone(),
                },
            )
        } else {
            let book = state.windows.live().book(&symbol);
            let book_is_fresh = book
                .as_ref()
                .is_some_and(|snapshot| is_recent_order_book(snapshot.timestamp, crate::now_ns()));
            let book_imbalance = book
                .as_ref()
                .filter(|_| book_is_fresh)
                .and_then(book_depth_imbalance);
            let mode = if venue.product == "usdt-m" {
                "Binance futures flow reflexivity · not options GEX"
            } else {
                "Binance spot flow convexity · not options GEX"
            };
            let mut spec = analytics_core::indicator_series::broker_flow_convexity_series(
                &candles,
                lookback,
                book_imbalance,
                mode,
            );
            if let Some(latest) = candles.last().map(|c| c.open_time) {
                line_observed_at_ns.insert("Aggressor imbalance ×3".into(), latest);
                line_observed_at_ns.insert("Price impact z-score".into(), latest);
            }
            if let Some(snapshot) = book.as_ref().filter(|_| book_imbalance.is_some()) {
                line_observed_at_ns.insert("Live book imbalance ×3".into(), snapshot.timestamp);
            }
            let mut data_basis = vec!["Binance candle aggressor-side volume split".into()];
            if book_imbalance.is_some() {
                data_basis.push("current live order-book depth imbalance".into());
            }
            let mut note = if book_imbalance.is_some() {
                "Historical bars use Binance's measured aggressor-side volume split; the book line is a current snapshot on the newest bar only.".to_string()
            } else {
                "Historical bars use Binance's measured aggressor-side volume split. No fresh live order-book snapshot is available, so its line is omitted.".to_string()
            };
            let status = broker_convexity_status(candles.len(), lookback, book_imbalance.is_some());
            if venue.product == "usdt-m" {
                let code = venue.symbol.as_str();
                let from = candles.first().map_or(from_ns, |c| c.open_time);
                let (funding, oi, global_ratio, top_position_ratio, basis) = tokio::join!(
                    crate::indicator_preview::fetch_funding_series(code, from, to_ns),
                    crate::indicator_preview::fetch_oi_series(code, from, to_ns),
                    crate::indicator_preview::fetch_long_short_ratio(
                        code,
                        from,
                        to_ns,
                        "globalLongShortAccountRatio"
                    ),
                    crate::indicator_preview::fetch_long_short_ratio(
                        code,
                        from,
                        to_ns,
                        "topLongShortPositionRatio"
                    ),
                    crate::indicator_preview::fetch_basis_series(code, from, to_ns),
                );
                if !funding.is_empty() {
                    let values = carry_market_points(&funding, &candles);
                    spec.lines
                        .push(analytics_core::indicator_series::SeriesLine {
                            name: "Funding rate (bps)".into(),
                            color: 0xfb7185,
                            values: values
                                .into_iter()
                                .map(|v| v.map(|x| (x * 10_000.0).clamp(-3.0, 3.0)))
                                .collect(),
                        });
                    data_basis.push("Binance USDT-M funding history".into());
                    if let Some(latest_bar) = candles.last().map(|c| c.open_time) {
                        if let Some(time) = latest_source_time(&funding, latest_bar) {
                            line_observed_at_ns.insert("Funding rate (bps)".into(), time);
                        }
                    }
                }
                if !oi.is_empty() {
                    let raw = carry_market_points(&oi, &candles);
                    let mut values = vec![None; raw.len()];
                    for i in 1..raw.len() {
                        if let (Some(prev), Some(now)) = (raw[i - 1], raw[i]) {
                            if prev > 0.0 {
                                values[i] = Some((((now / prev) - 1.0) * 100.0).clamp(-3.0, 3.0));
                            }
                        }
                    }
                    spec.lines
                        .push(analytics_core::indicator_series::SeriesLine {
                            name: "Open-interest change (%)".into(),
                            color: 0x34d399,
                            values,
                        });
                    data_basis.push("Binance USDT-M open-interest history".into());
                    if oi.len() >= 2 {
                        if let Some(latest_bar) = candles.last().map(|c| c.open_time) {
                            if let Some(time) = latest_source_time(&oi, latest_bar) {
                                line_observed_at_ns.insert("Open-interest change (%)".into(), time);
                            }
                        }
                    }
                }
                if !basis.is_empty() {
                    let basis_values = carry_market_points(&basis, &candles);
                    spec.lines
                        .push(analytics_core::indicator_series::SeriesLine {
                            name: "Perpetual-index basis (bps)".into(),
                            color: 0xfacc15,
                            values: basis_values
                                .into_iter()
                                .map(|v| v.map(|x| (x * 10_000.0).clamp(-3.0, 3.0)))
                                .collect(),
                        });
                    data_basis.push("Binance USDⓈ-M perpetual/index basis rate".into());
                    if let Some(latest_bar) = candles.last().map(|c| c.open_time) {
                        if let Some(time) = latest_source_time(&basis, latest_bar) {
                            line_observed_at_ns.insert("Perpetual-index basis (bps)".into(), time);
                        }
                    }
                }
                for (points, name, basis) in [
                    (
                        global_ratio,
                        "Global account long/short imbalance",
                        "Binance global long/short account ratio",
                    ),
                    (
                        top_position_ratio,
                        "Top-trader position long/short imbalance",
                        "Binance top-trader long/short position ratio",
                    ),
                ] {
                    if !points.is_empty() {
                        let normalized = points
                            .into_iter()
                            .map(|(time, ratio)| {
                                (time, ((ratio - 1.0) / (ratio + 1.0)).clamp(-1.0, 1.0))
                            })
                            .collect::<Vec<_>>();
                        let values = carry_market_points(&normalized, &candles);
                        spec.lines
                            .push(analytics_core::indicator_series::SeriesLine {
                                name: name.into(),
                                color: if name.starts_with("Global") {
                                    0xf472b6
                                } else {
                                    0xa78bfa
                                },
                                values: values.into_iter().map(|v| v.map(|x| x * 3.0)).collect(),
                            });
                        data_basis.push(basis.into());
                        if let Some(latest_bar) = candles.last().map(|c| c.open_time) {
                            if let Some(time) = latest_source_time(&normalized, latest_bar) {
                                line_observed_at_ns.insert(name.into(), time);
                            }
                        }
                    }
                }
                note.push_str(" Funding, open interest, positioning ratios and perpetual basis appear only when Binance returns observations for this window. Top-trader ratios require BINANCE_API_KEY on the server. Positioning ratios and basis history are limited to the latest 30 days and use the coarsest supported interval needed to fit the requested window. Ratio and basis lines are normalized around neutral; they are market context, not dealer gamma or a forecast. Liquidation history is not supplied by the available public history endpoint.");
            }
            (
                spec,
                IndicatorProvenance {
                    mode: if venue.product == "usdt-m" {
                        "binance_futures_flow_reflexivity"
                    } else {
                        "binance_spot_flow_convexity"
                    }
                    .into(),
                    data_basis,
                    status: status.into(),
                    note,
                    options_gex: false,
                    line_observed_at_ns,
                },
            )
        };
        let zones = broker_retracement_zones(&candles, tf.nanos());
        return Ok(Json(IndicatorSeriesResponse {
            symbol,
            times,
            spec,
            zones,
            provenance: Some(provenance),
        }));
    }
    let spec = analytics_core::indicator_series::indicator_series_for_version(
        &query.concept,
        spec_entry.version,
        &candles,
        &parameters,
    )
    .ok_or_else(|| {
        ApiError::bad_request(
            "SERIES_UNAVAILABLE",
            format!("`{}` produced no series over this window", query.concept),
        )
    })?;
    Ok(Json(IndicatorSeriesResponse {
        symbol,
        times: candles.iter().map(|c| c.open_time).collect(),
        spec,
        zones: Vec::new(),
        provenance: None,
    }))
}

/// Find recent broker-confirmed swing areas where price may retrace.
/// Binance uses aggressor-side flow confirmation; quote-only feeds use candle
/// rejection shape. These are market-structure estimates, not options GEX.
fn broker_retracement_zones(
    candles: &[analytics_core::types::Candle],
    timeframe_ns: i64,
) -> Vec<chart_engine::indicator::IndicatorZone> {
    use chart_engine::indicator::{IndicatorZone, ZoneState};

    if candles.len() < 5 || timeframe_ns <= 0 {
        return Vec::new();
    }
    let last = candles.len() - 1;
    let end_time = candles[last]
        .open_time
        .saturating_add(timeframe_ns.saturating_mul(120));
    let has_aggressor_flow = candles.iter().any(|c| c.buy_volume + c.sell_volume > 0.0);
    let mut demand = Vec::new();
    let mut supply = Vec::new();

    for i in 2..last.saturating_sub(1) {
        let candle = &candles[i];
        let range = candle.high - candle.low;
        if !range.is_finite() || range <= 0.0 {
            continue;
        }
        let is_pivot_low = candle.low <= candles[i - 1].low
            && candle.low <= candles[i - 2].low
            && candle.low <= candles[i + 1].low
            && candle.low <= candles[i + 2].low;
        let is_pivot_high = candle.high >= candles[i - 1].high
            && candle.high >= candles[i - 2].high
            && candle.high >= candles[i + 1].high
            && candle.high >= candles[i + 2].high;
        let total = candle.buy_volume + candle.sell_volume;
        let imbalance = (total > 0.0).then(|| (candle.buy_volume - candle.sell_volume) / total);
        let lower_rejection = candle.open.min(candle.close) - candle.low;
        let upper_rejection = candle.high - candle.open.max(candle.close);
        let demand_confirmed = if has_aggressor_flow {
            imbalance.is_some_and(|v| v >= 0.15) || lower_rejection / range >= 0.35
        } else {
            lower_rejection / range >= 0.2
        };
        let supply_confirmed = if has_aggressor_flow {
            imbalance.is_some_and(|v| v <= -0.15) || upper_rejection / range >= 0.35
        } else {
            upper_rejection / range >= 0.2
        };

        if is_pivot_low && demand_confirmed {
            let high = candle.open.max(candle.close).min(candle.high);
            if high > candle.low {
                demand.push((i, candle.low, high));
            }
        }
        if is_pivot_high && supply_confirmed {
            let low = candle.open.min(candle.close).max(candle.low);
            if candle.high > low {
                supply.push((i, low, candle.high));
            }
        }
    }

    let mut zones = Vec::new();
    for (side, candidates) in [("demand", demand), ("supply", supply)] {
        for (i, low, high) in candidates.into_iter().rev().take(2) {
            let current = &candles[last];
            let (touched, invalidated) = if side == "demand" {
                (current.low <= high, current.close < low)
            } else {
                (current.high >= low, current.close > high)
            };
            let state = if invalidated {
                ZoneState::Invalidated
            } else if touched {
                ZoneState::Tapped
            } else {
                ZoneState::Active
            };
            zones.push(IndicatorZone {
                id: format!("broker-convexity-{side}-{i}"),
                start_time: candles[i].open_time,
                end_time,
                price_low: low,
                price_high: high,
                label: format!("Convexity {side} · retracement"),
                state,
            });
        }
    }
    zones
}

fn book_depth_imbalance(book: &analytics_core::types::OrderBookSnapshot) -> Option<f64> {
    let bid: f64 = book.bids.iter().take(20).map(|level| level.quantity).sum();
    let ask: f64 = book.asks.iter().take(20).map(|level| level.quantity).sum();
    let total = bid + ask;
    (total > 0.0).then_some((bid - ask) / total)
}

const LIVE_ORDER_BOOK_MAX_AGE_NS: i64 = 30_000_000_000;

fn is_recent_order_book(timestamp_ns: i64, now_ns: i64) -> bool {
    let age = now_ns.saturating_sub(timestamp_ns);
    (0..=LIVE_ORDER_BOOK_MAX_AGE_NS).contains(&age)
}

fn broker_convexity_status(
    candle_count: usize,
    lookback: usize,
    has_fresh_book: bool,
) -> &'static str {
    if candle_count < lookback {
        "warming_up"
    } else if has_fresh_book {
        "ready"
    } else {
        "partial"
    }
}

fn carry_market_points(
    points: &[(i64, f64)],
    candles: &[analytics_core::types::Candle],
) -> Vec<Option<f64>> {
    let mut ordered = points.to_vec();
    ordered.sort_by_key(|point| point.0);
    let mut cursor = 0;
    let mut latest = None;
    candles
        .iter()
        .map(|candle| {
            while cursor < ordered.len() && ordered[cursor].0 <= candle.open_time {
                latest = Some(ordered[cursor].1);
                cursor += 1;
            }
            latest
        })
        .collect()
}

fn latest_source_time(points: &[(i64, f64)], at_or_before_ns: i64) -> Option<i64> {
    points
        .iter()
        .filter(|(time, value)| *time <= at_or_before_ns && value.is_finite())
        .map(|(time, _)| *time)
        .max()
}

/// `POST /compositions/backtest` body.
#[derive(Debug, Deserialize)]
pub struct BacktestRequest {
    /// The composition document.
    pub document: market_data::composer::Composition,
    /// The instrument to replay.
    pub symbol: String,
    /// How many bars to replay (default 500).
    #[serde(default = "default_backtest_limit")]
    pub limit: usize,
}

fn default_backtest_limit() -> usize {
    500
}

/// One fired signal as the response reports it.
#[derive(Debug, Serialize)]
pub struct SignalReport {
    /// The bar index it fired on.
    pub bar: usize,
    /// Long or short.
    pub long: bool,
    /// The stop level (structure stops), when set.
    pub stop_level: Option<f64>,
    /// The satisfying concepts.
    pub evidence: Vec<String>,
}

/// `POST /compositions/backtest`: validate, replay, simulate, report.
pub async fn backtest(
    State(state): State<AppState>,
    user: crate::auth::UserContext,
    crate::extract::ApiJson(request): crate::extract::ApiJson<BacktestRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use market_data::composer::{Composer, SizeKind, StopKind};

    let errors = market_data::composer::validate(&request.document);
    if let Err(errors) = errors {
        return Ok(Json(serde_json::json!({
            "valid": false,
            "errors": errors.iter().map(|e| format!("{e}")).collect::<Vec<_>>(),
        })));
    }
    let tf = request
        .document
        .timeframe
        .parse::<analytics_core::types::Timeframe>()
        .expect("validated above");
    let symbol = request.symbol.to_uppercase();

    // The backtest allowance is charged before any window is read. A invalid
    // document above costs nothing: the user never got as far as a run.
    let entitlements = crate::billing::enforce_usage(
        &state,
        user.user_id,
        crate::billing::UsageMetric::Backtest,
        1,
    )
    .await?;
    let plan_id = entitlements
        .as_ref()
        .map_or(crate::billing::PlanId::Free, |entitlements| {
            entitlements.plan
        });
    let limits = crate::billing::plan(plan_id).limits;

    let to_ns = crate::now_ns();
    let mut limit = request.limit;
    let mut from_ns = to_ns - limit as i64 * tf.nanos();
    let mut history_clamped = false;
    if limits.history_days >= 0 {
        let earliest = to_ns - limits.history_days * 86_400 * 1_000_000_000;
        if from_ns < earliest {
            from_ns = earliest;
            limit = ((to_ns - earliest) / tf.nanos()).max(0) as usize;
            history_clamped = true;
        }
    }
    if limit < 30 {
        return Err(crate::billing::BillingError::LimitReached {
            resource: "history_days".to_string(),
            limit: limits.history_days,
            plan: plan_id,
        }
        .into());
    }

    let window = state
        .windows
        .candles_capped(&symbol, tf, from_ns, to_ns, limit)
        .await
        .map_err(|e| ApiError::unavailable(format!("no candles for {symbol}: {e}")))?;
    let candles = window.candles;
    if candles.len() < 30 {
        return Err(ApiError::coded(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "BACKTEST_WINDOW_THIN",
            format!(
                "only {} bars for {symbol} {tf} -- a composition needs history to mean anything",
                candles.len()
            ),
        ));
    }

    // Replay: the multi-timeframe core, shared with the agent's runner --
    // every condition's own timeframe is resampled from the base series and
    // fed with its tag.
    let plan = market_data::composer::DetectionPlan::for_catalog(&request.document.parameters);
    let mut extra_series = Vec::new();
    for name in market_data::composer::involved_timeframes(&request.document) {
        if let Ok(extra) = name.parse::<analytics_core::types::Timeframe>() {
            if extra != tf && extra.nanos() > tf.nanos() {
                extra_series.push((extra, analytics_core::resample::resample(&candles, extra)));
            }
        }
    }
    // The cross-instrument series: the document's second symbol, when it has one.
    let mut extra_symbols: Vec<(String, Vec<analytics_core::types::Candle>)> = Vec::new();
    if let Some(sym2) = &request.document.symbol2 {
        let sym2 = sym2.to_uppercase();
        let window2 = state
            .windows
            .candles_capped(&sym2, tf, from_ns, to_ns, request.limit)
            .await
            .map_err(|e| {
                ApiError::bad_request("SYMBOL2_THIN", format!("no candles for {sym2}: {e}"))
            })?;
        extra_symbols.push((sym2, window2.candles));
    }
    let evaluation = market_data::composer::evaluate_mtf(
        &request.document,
        &plan,
        &symbol,
        tf,
        &candles,
        &extra_series,
        &extra_symbols,
    );
    let signals = evaluation.signals;

    // Signals become sim intents: entry at the signal bar (next-open fill,
    // like every other path), the structure stop from the satisfying level
    // or the ATR multiple.
    let atrs = analytics_core::indicators::atr(&candles, 14);
    // The run's capital basis for the volatility-adjusted sizing below.
    let knobs_initial_capital = 10_000.0;
    let mut intents: Vec<(usize, pine_lite::interp::Intent)> = Vec::new();
    for signal in &signals {
        let stop = match &request.document.risk.stop {
            StopKind::Structure => signal.stop_level,
            StopKind::AtrMultiple { multiple } => {
                let entry_bar = (signal.bar + 1).min(candles.len() - 1);
                atrs[entry_bar].map(|atr| {
                    let entry = candles[entry_bar].open;
                    if signal.long {
                        entry - multiple * atr
                    } else {
                        entry + multiple * atr
                    }
                })
            }
        };
        // The sizing: absolute for Fixed, percent-of-equity for
        // FixedFractional and Kelly (the two-pass form measures the first
        // run and bets the capped fraction on the second), and the
        // volatility-adjusted absolute -- the risk fraction divided by the
        // stop's own distance, on the run's initial capital (the documented
        // approximation: equity drifts inside the run, the sizing does not
        // chase it).
        let qty = match &request.document.risk.sizing {
            SizeKind::Fixed { quantity } => Some(*quantity),
            SizeKind::VolatilityAdjusted { risk_fraction } => stop.map(|stop_price| {
                // The distance is to the stop the trade ACTUALLY brackets
                // on -- sizing off the event's own level while the bracket
                // is ATR-placed is how a 1% risk budget became a 35% loss.
                let entry_bar = (signal.bar + 1).min(candles.len() - 1);
                let distance = (candles[entry_bar].open - stop_price).abs();
                analytics_core::risk::vol_adjusted_qty(
                    knobs_initial_capital,
                    *risk_fraction,
                    distance,
                )
            }),
            _ => None,
        };
        intents.push((
            signal.bar,
            pine_lite::interp::Intent::Entry {
                id: "C".to_string(),
                long: signal.long,
                qty,
            },
        ));
        if let Some(stop) = stop {
            intents.push((
                signal.bar,
                pine_lite::interp::Intent::Exit {
                    id: "C".to_string(),
                    stop: Some(stop),
                    limit: None,
                    trail_points: None,
                    trail_offset: None,
                    trail_price: None,
                    qty_percent: None,
                },
            ));
        }
    }
    let knobs = pine_lite::sim::StrategyHeader {
        default_qty_type: match &request.document.risk.sizing {
            SizeKind::FixedFractional { .. } | SizeKind::Kelly { .. } => {
                pine_lite::sim::QtyType::PercentOfEquity
            }
            SizeKind::Fixed { .. } | SizeKind::VolatilityAdjusted { .. } => {
                pine_lite::sim::QtyType::Fixed
            }
        },
        default_qty_value: match &request.document.risk.sizing {
            SizeKind::FixedFractional { percent } => *percent,
            SizeKind::Kelly { cap } => *cap * 100.0,
            SizeKind::Fixed { quantity } => *quantity,
            SizeKind::VolatilityAdjusted { .. } => 1.0,
        },
        initial_capital: knobs_initial_capital,
        guards: request.document.risk.guards,
        management: request.document.risk.management,
        // Instrument flavor stamps like every other path: Deriv symbols
        // backtest as contracts, not spot positions.
        contracts: market_data::broker::VenueSymbol::parse(&symbol).broker == "deriv",
        ..pine_lite::sim::StrategyHeader::default()
    };
    // The Kelly two-pass: the first run measures the win rate and payoff,
    // the second bets the capped fraction. Honest and documented: the stats
    // of the SAME signals on the SAME window, not a fitted edge.
    let simulation = if let SizeKind::Kelly { cap } = &request.document.risk.sizing {
        let first = pine_lite::sim::simulate(&intents, &candles, &knobs);
        let w = first.report.win_rate / 100.0;
        let payoff = first.report.profit_factor.max(0.01) * (1.0 - w).max(0.01) / w.max(0.01);
        let fraction = analytics_core::risk::capped_kelly(w, payoff, *cap);
        let mut kelly_knobs = knobs.clone();
        kelly_knobs.default_qty_value = fraction * 100.0;
        pine_lite::sim::simulate(&intents, &candles, &kelly_knobs)
    } else {
        pine_lite::sim::simulate(&intents, &candles, &knobs)
    };

    // The risk analytics the report owes the reader: the ruin probability
    // and the Kelly suggestion from the run's own statistics.
    let w = simulation.report.win_rate / 100.0;
    let payoff = simulation.report.profit_factor.max(0.01) * (1.0 - w).max(0.01) / w.max(0.01);
    let risk_fraction = match &request.document.risk.sizing {
        SizeKind::FixedFractional { percent } => *percent / 100.0,
        SizeKind::VolatilityAdjusted { risk_fraction } => *risk_fraction,
        SizeKind::Kelly { cap } => analytics_core::risk::capped_kelly(w, payoff, *cap),
        SizeKind::Fixed { .. } => 0.01,
    };
    let ruin = analytics_core::risk::risk_of_ruin(w, payoff, risk_fraction.max(0.001), 0.5);
    let kelly_suggested = analytics_core::risk::kelly_fraction(w, payoff);

    Ok(Json(serde_json::json!({
        "valid": true,
        "name": request.document.name,
        "symbol": symbol,
        "timeframe": request.document.timeframe,
        "history_days": limits.history_days,
        "history_clamped": history_clamped,
        "bars": candles.len(),
        "signals": signals.iter().map(|s| SignalReport {
            bar: s.bar,
            long: s.long,
            stop_level: s.stop_level,
            evidence: s.evidence.clone(),
        }).collect::<Vec<_>>(),
        "simulation": {
            "net_profit": simulation.report.net_profit,
            "total_trades": simulation.report.total_trades,
            "win_rate": simulation.report.win_rate,
            "profit_factor": simulation.report.profit_factor,
            "max_drawdown": simulation.report.max_drawdown,
        },
        "diagnostics": {
            "leaves": evaluation.diagnostics.iter().map(|(key, at, level, zone)| serde_json::json!({
                "key": match (&key.0, &key.1) {
                    (Some(sym), Some(tf)) => format!("{sym}:{tf}:{}", key.2),
                    (None, Some(tf)) => format!("{tf}:{}", key.2),
                    (Some(sym), None) => format!("{sym}:{}", key.2),
                    (None, None) => key.2.clone(),
                },
                "satisfied": at.is_some(),
                "last_bar": at,
                "level": level,
                "zone": zone,
            })).collect::<Vec<_>>(),
        },
        "risk": {
            "risk_of_ruin": ruin,
            "kelly_suggested": kelly_suggested,
        },
    })))
}

/// `POST /compositions/generate` body: describe a strategy, get a
/// validated composition back (the AI-as-architect flow).
#[derive(Debug, Deserialize)]
pub struct GenerateRequest {
    /// The strategy in the user's words.
    pub description: String,
    /// The instrument it composes for (gates the catalog it may use).
    pub symbol: String,
}

/// `POST /compositions/generate`: the AI composition flow.
pub async fn generate(
    State(state): State<AppState>,
    user: crate::auth::UserContext,
    crate::extract::ApiJson(request): crate::extract::ApiJson<GenerateRequest>,
) -> Result<Json<crate::composition_codegen::GeneratedComposition>, ApiError> {
    crate::agent_routes::check_agent_limit(&state, &user)?;
    if request.description.trim().len() < 10 {
        return Err(ApiError::bad_request(
            "DESCRIPTION_THIN",
            "describe the strategy: what it waits for, in what order, and how it protects itself",
        ));
    }
    let symbol = request.symbol.to_uppercase();
    if market_data::concepts::available_for(&symbol).is_empty() {
        return Err(ApiError::coded(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "VENUE_UNKNOWN",
            format!("no concepts are registered for `{symbol}` -- is the symbol spelled right?"),
        ));
    }
    let agent = crate::provider_routes::resolve_agent(&state, &user).await?;
    crate::billing::enforce_usage(
        &state,
        user.user_id,
        crate::billing::UsageMetric::AiCredit,
        crate::billing::CREDIT_STRATEGY_GENERATION,
    )
    .await?;
    let generated = crate::composition_codegen::generate_composition(
        agent.llm().as_ref(),
        &symbol,
        &request.description,
        4096,
    )
    .await
    .map_err(|e| ApiError::unavailable(format!("the composition agent failed: {e}")))?;
    Ok(Json(generated))
}

#[cfg(test)]
mod tests {
    use super::{
        broker_convexity_status, broker_retracement_zones, is_recent_order_book,
        latest_source_time, LIVE_ORDER_BOOK_MAX_AGE_NS,
    };

    fn test_candle(
        index: usize,
        low: f64,
        high: f64,
        open: f64,
        close: f64,
    ) -> analytics_core::types::Candle {
        analytics_core::types::Candle {
            symbol: "TESTUSDT".into(),
            timeframe: analytics_core::types::Timeframe::M1,
            open_time: index as i64 * 60_000_000_000,
            open,
            high,
            low,
            close,
            volume: 10.0,
            buy_volume: 0.0,
            sell_volume: 0.0,
        }
    }

    #[test]
    fn broker_retracement_zones_use_quote_rejections_and_extend_forward() {
        let bars = vec![
            test_candle(0, 103.0, 106.0, 104.0, 105.0),
            test_candle(1, 102.0, 105.0, 103.0, 104.0),
            test_candle(2, 100.0, 104.0, 101.0, 103.0),
            test_candle(3, 102.0, 105.0, 103.0, 104.0),
            test_candle(4, 103.0, 106.0, 104.0, 105.0),
            test_candle(5, 104.0, 107.0, 105.0, 106.0),
            test_candle(6, 105.0, 108.0, 106.0, 107.0),
        ];
        let zones = broker_retracement_zones(&bars, 60_000_000_000);
        let demand = zones
            .iter()
            .find(|zone| zone.label.contains("demand"))
            .expect("demand zone");
        assert_eq!(demand.start_time, bars[2].open_time);
        assert_eq!(demand.price_low, 100.0);
        assert!(demand.price_high > demand.price_low);
        assert!(demand.end_time > bars.last().unwrap().open_time);
        assert_eq!(demand.state, chart_engine::indicator::ZoneState::Active);
    }

    #[test]
    fn latest_source_time_never_reports_a_carried_future_observation() {
        let points = [(100, 1.0), (200, 2.0), (300, f64::NAN)];
        assert_eq!(latest_source_time(&points, 250), Some(200));
        assert_eq!(latest_source_time(&points, 400), Some(200));
        assert_eq!(latest_source_time(&points, 50), None);
    }

    #[test]
    fn live_book_freshness_and_partial_status_are_explicit() {
        assert!(is_recent_order_book(1_000, 1_000));
        assert!(is_recent_order_book(0, LIVE_ORDER_BOOK_MAX_AGE_NS));
        assert!(!is_recent_order_book(0, LIVE_ORDER_BOOK_MAX_AGE_NS + 1));
        assert!(!is_recent_order_book(1_001, 1_000));
        assert_eq!(broker_convexity_status(19, 20, true), "warming_up");
        assert_eq!(broker_convexity_status(20, 20, true), "ready");
        assert_eq!(broker_convexity_status(20, 20, false), "partial");
    }

    #[test]
    fn the_catalog_covers_the_seed_concepts_with_channel_names() {
        let entries: Vec<&str> = market_data::concepts::concept_registry()
            .iter()
            .map(|c| c.id)
            .collect();
        for expected in [
            "smc.bos",
            "smc.choch",
            "smc.liquidity_sweep",
            "smc.fvg",
            "sd.zone_tested",
            "volume.spike",
            "order_flow.delta_shift",
        ] {
            assert!(entries.contains(&expected), "{expected} registered");
        }
    }

    #[test]
    fn availability_matches_the_channel_rule_for_deriv_and_spot() {
        let deriv = market_data::concepts::available_for("DERIV:Volatility 75");
        let spot = market_data::concepts::available_for("BTCUSDT");
        assert!(deriv.len() < spot.len(), "synthetics serve fewer concepts");
        assert_eq!(
            spot.len() - deriv.len(),
            7,
            "delta_shift (aggressor data) and the six MACRO releases separate them -- a synthetic index reads neither order flow nor the BLS nor the Fed"
        );
    }
}
