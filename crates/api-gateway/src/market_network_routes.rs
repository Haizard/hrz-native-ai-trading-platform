//! Cross-instrument transfer-entropy network over aligned completed candles.
//!
//! This exposes the existing deterministic market-network estimator as a
//! market-data read. The directed edges measure lagged information dependence;
//! they do not establish causal influence or a trading signal.

use std::collections::{BTreeMap, BTreeSet};

use analytics_core::complexity_methods::{market_network, TransmissionEdge};
use analytics_core::types::{Candle, Timeframe};
use analytics_core::{
    copula_dependence, discover_lagged_causal_candidates, random_matrix_report,
    spectral_graph_report, CausalCandidateEdge, CausalDiscoveryConfig, CopulaDependenceReport,
    RandomMatrixReport, SpectralGraphReport,
};
use axum::extract::State;
use axum::Json;
use futures::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::extract::ApiQuery;
use crate::AppState;

const DEFAULT_BARS: usize = 180;
const MAX_BARS: usize = 500;
const MIN_ALIGNED_CANDLES: usize = 31;
const MAX_SYMBOLS: usize = 12;
const DEFAULT_BINS: usize = 4;
const MAX_BINS: usize = 8;
const MIN_CAUSAL_CANDLES: usize = 42;
const MAX_CAUSAL_CONDITIONING_ORDER: usize = 3;

/// Query for `GET /market-network`.
#[derive(Debug, Deserialize)]
pub struct MarketNetworkQuery {
    /// Two to twelve comma-separated instruments; namespaced symbols are
    /// supported for Alpaca and OANDA.
    pub symbols: String,
    /// Candle timeframe; defaults to `1h`.
    pub timeframe: Option<String>,
    /// Trailing candle count per instrument, capped at 500.
    pub bars: Option<usize>,
    /// Number of categorical bins used by transfer entropy, capped at 8.
    pub bins: Option<usize>,
}

/// Query for `GET /causal-network`.
#[derive(Debug, Deserialize)]
pub struct CausalNetworkQuery {
    /// Two to twelve comma-separated instruments; namespaced symbols are supported.
    pub symbols: String,
    /// Candle timeframe; defaults to `1h`.
    pub timeframe: Option<String>,
    /// Trailing candle count per instrument, capped at 500.
    pub bars: Option<usize>,
    /// Fisher-z conditional-independence threshold, from 0.001 to 0.2.
    pub alpha: Option<f64>,
    /// Maximum lagged conditioning-set size, capped at 3.
    pub max_conditioning_order: Option<usize>,
}

/// Lagged conditional-dependence graph over completed market returns.
#[derive(Debug, Serialize)]
pub struct CausalNetworkResponse {
    /// Timeframe analyzed.
    pub timeframe: String,
    /// Instruments included in the aligned analysis.
    pub symbols: Vec<String>,
    /// Exact timestamp-aligned candles used for every instrument.
    pub aligned_candles: usize,
    /// Return observations used by the conditional-independence tests.
    pub samples: usize,
    /// Last completed aligned candle time, in unix milliseconds.
    pub as_of_ms: Option<i64>,
    /// Candidate lagged edges; not established causal effects.
    pub edges: Vec<CausalCandidateEdge>,
    /// Requested symbols excluded due to fetch or overlap issues.
    pub failures: Vec<MarketNetworkFailure>,
    /// Interpretation limitation.
    pub limitation: &'static str,
}

/// One instrument that could not contribute aligned observations.
#[derive(Debug, Serialize)]
pub struct MarketNetworkFailure {
    /// Requested instrument.
    pub symbol: String,
    /// Why its data could not be used.
    pub reason: String,
}

/// Cross-instrument lagged information-dependence report.
#[derive(Debug, Serialize)]
pub struct MarketNetworkResponse {
    /// Timeframe analyzed.
    pub timeframe: String,
    /// Transfer-entropy bin count.
    pub bins: usize,
    /// Symbols included in the aligned network.
    pub symbols: Vec<String>,
    /// Number of exact timestamp-aligned candles used for every edge.
    pub aligned_candles: usize,
    /// Last completed aligned candle time, in unix milliseconds.
    pub as_of_ms: Option<i64>,
    /// Directed lagged information-dependence edges.
    pub edges: Vec<TransmissionEdge>,
    /// Empirical rank and tail-dependence estimates for each symbol pair.
    #[serde(default)]
    pub copula_dependence: Vec<CopulaDependenceReport>,
    /// Correlation-matrix random-matrix diagnostic, when sufficient data exist.
    #[serde(default)]
    pub random_matrix: Option<RandomMatrixReport>,
    /// Spectral graph summary over the transfer-entropy network.
    #[serde(default)]
    pub spectral_graph: Option<SpectralGraphReport>,
    /// Requested symbols excluded due to fetch or overlap issues.
    pub failures: Vec<MarketNetworkFailure>,
    /// Interpretation limitation.
    pub limitation: &'static str,
}

/// Read a deterministic transfer-entropy network across named instruments.
pub async fn get(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<MarketNetworkQuery>,
) -> Result<Json<MarketNetworkResponse>, ApiError> {
    let symbols = parse_symbols(&query.symbols)?;
    let timeframe = query
        .timeframe
        .as_deref()
        .unwrap_or("1h")
        .parse::<Timeframe>()
        .map_err(|_| {
            ApiError::bad_request(
                "unknown_timeframe",
                "timeframe is not supported by this platform",
            )
        })?;
    let bars = query
        .bars
        .unwrap_or(DEFAULT_BARS)
        .clamp(MIN_ALIGNED_CANDLES, MAX_BARS);
    let bins = query.bins.unwrap_or(DEFAULT_BINS).clamp(2, MAX_BINS);

    let windows = state.windows.clone();
    let fetched = stream::iter(symbols.clone())
        .map({
            let windows = windows.clone();
            move |symbol| {
                let windows = windows.clone();
                async move {
                    (
                        symbol.clone(),
                        windows.latest(&symbol, timeframe, bars).await,
                    )
                }
            }
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;

    let mut failures = Vec::new();
    let mut series = Vec::new();
    for (symbol, result) in fetched {
        match result {
            Ok(window) => series.push((symbol, window.candles)),
            Err(error) => failures.push(MarketNetworkFailure {
                symbol,
                reason: error.to_string(),
            }),
        }
    }

    let (aligned, aligned_candles) = align_series(series);
    let symbols: Vec<String> = aligned.iter().map(|(symbol, _)| symbol.clone()).collect();
    let edges = market_network(
        &aligned
            .iter()
            .map(|(symbol, candles)| (symbol.as_str(), candles.as_slice()))
            .collect::<Vec<_>>(),
        bins,
    );
    let aligned_refs = aligned
        .iter()
        .map(|(symbol, candles)| (symbol.as_str(), candles.as_slice()))
        .collect::<Vec<_>>();
    let copula = copula_dependence(&aligned_refs);
    let random_matrix = random_matrix_report(&aligned_refs);
    let spectral_graph = spectral_graph_report(&symbols, &edges);

    if aligned.len() < 2 || aligned_candles < MIN_ALIGNED_CANDLES {
        let reason = if aligned.len() < 2 {
            "fewer than two requested instruments returned usable candle data".to_string()
        } else {
            format!(
                "only {aligned_candles} exact timestamp-aligned completed candles; at least {MIN_ALIGNED_CANDLES} are required"
            )
        };
        for symbol in symbols {
            failures.push(MarketNetworkFailure {
                symbol,
                reason: reason.clone(),
            });
        }
        return Ok(Json(MarketNetworkResponse {
            timeframe: timeframe.as_str().to_string(),
            bins,
            symbols: Vec::new(),
            aligned_candles,
            as_of_ms: None,
            edges: Vec::new(),
            copula_dependence: Vec::new(),
            random_matrix: None,
            spectral_graph: None,
            failures,
            limitation: "transfer entropy measures lagged information dependence in observational data; finite-sample bias is not permutation-tested, and edges are not causal proof, calibrated probabilities, or trading signals",
        }));
    }

    let as_of_ms = aligned
        .first()
        .and_then(|(_, candles)| candles.last())
        .map(|candle| candle.open_time.saturating_add(timeframe.nanos()) / 1_000_000);

    Ok(Json(MarketNetworkResponse {
        timeframe: timeframe.as_str().to_string(),
        bins,
        symbols,
        aligned_candles,
        as_of_ms,
        edges,
        copula_dependence: copula,
        random_matrix,
        spectral_graph,
        failures,
        limitation: "transfer entropy measures lagged information dependence in observational data; finite-sample bias is not permutation-tested, and edges are not causal proof, calibrated probabilities, or trading signals",
    }))
}

/// Discover candidate lagged dependencies with a bounded deterministic CI screen.
pub async fn get_causal(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<CausalNetworkQuery>,
) -> Result<Json<CausalNetworkResponse>, ApiError> {
    let symbols = parse_symbols(&query.symbols)?;
    let timeframe = query
        .timeframe
        .as_deref()
        .unwrap_or("1h")
        .parse::<Timeframe>()
        .map_err(|_| {
            ApiError::bad_request(
                "unknown_timeframe",
                "timeframe is not supported by this platform",
            )
        })?;
    let bars = query
        .bars
        .unwrap_or(DEFAULT_BARS)
        .clamp(MIN_CAUSAL_CANDLES, MAX_BARS);
    let alpha = query.alpha.unwrap_or(0.01);
    if !alpha.is_finite() || !(0.001..=0.2).contains(&alpha) {
        return Err(ApiError::bad_request(
            "invalid_causal_alpha",
            "alpha must be between 0.001 and 0.2",
        ));
    }
    let max_conditioning_order = query.max_conditioning_order.unwrap_or(2);
    if max_conditioning_order > MAX_CAUSAL_CONDITIONING_ORDER {
        return Err(ApiError::bad_request(
            "invalid_causal_conditioning_order",
            format!("max_conditioning_order must be at most {MAX_CAUSAL_CONDITIONING_ORDER}"),
        ));
    }
    let config = CausalDiscoveryConfig {
        alpha,
        max_conditioning_order,
    };

    let windows = state.windows.clone();
    let fetched = stream::iter(symbols.clone())
        .map({
            let windows = windows.clone();
            move |symbol| {
                let windows = windows.clone();
                async move {
                    (
                        symbol.clone(),
                        windows.latest(&symbol, timeframe, bars).await,
                    )
                }
            }
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;

    let mut failures = Vec::new();
    let mut series = Vec::new();
    for (symbol, result) in fetched {
        match result {
            Ok(window) => series.push((symbol, window.candles)),
            Err(error) => failures.push(MarketNetworkFailure {
                symbol,
                reason: error.to_string(),
            }),
        }
    }

    let (aligned, aligned_candles) = align_series(series);
    let included_symbols = aligned
        .iter()
        .map(|(symbol, _)| symbol.clone())
        .collect::<Vec<_>>();
    if aligned.len() < 2 || aligned_candles < MIN_CAUSAL_CANDLES {
        return Err(ApiError::bad_request(
            "insufficient_causal_history",
            format!(
                "causal discovery needs at least two instruments and {MIN_CAUSAL_CANDLES} aligned completed candles; got {} instruments and {aligned_candles} candles",
                aligned.len()
            ),
        ));
    }

    let edges = discover_lagged_causal_candidates(
        &aligned
            .iter()
            .map(|(symbol, candles)| (symbol.as_str(), candles.as_slice()))
            .collect::<Vec<_>>(),
        config,
    )
    .map_err(|error| {
        ApiError::bad_request("invalid_causal_discovery_request", error.to_string())
    })?;
    let as_of_ms = aligned
        .first()
        .and_then(|(_, candles)| candles.last())
        .map(|candle| candle.open_time.saturating_add(timeframe.nanos()) / 1_000_000);

    Ok(Json(CausalNetworkResponse {
        timeframe: timeframe.as_str().to_string(),
        symbols: included_symbols,
        aligned_candles,
        samples: edges.samples,
        as_of_ms,
        edges: edges.edges,
        failures,
        limitation: edges.limitation,
    }))
}

fn parse_symbols(raw: &str) -> Result<Vec<String>, ApiError> {
    let mut symbols = Vec::new();
    let mut seen = BTreeSet::new();
    for part in raw.split(',') {
        let symbol = part.trim().to_uppercase();
        if !symbol.is_empty() && seen.insert(symbol.clone()) {
            symbols.push(symbol);
        }
    }
    if symbols.len() < 2 {
        return Err(ApiError::bad_request(
            "too_few_symbols",
            "market network requires at least two distinct symbols",
        ));
    }
    if symbols.len() > MAX_SYMBOLS {
        return Err(ApiError::bad_request(
            "too_many_symbols",
            format!("market network supports at most {MAX_SYMBOLS} distinct symbols"),
        ));
    }
    Ok(symbols)
}

fn align_series(series: Vec<(String, Vec<Candle>)>) -> (Vec<(String, Vec<Candle>)>, usize) {
    if series.is_empty() {
        return (Vec::new(), 0);
    }
    let mut indexed = Vec::with_capacity(series.len());
    for (symbol, candles) in series {
        let by_time: BTreeMap<i64, Candle> = candles
            .into_iter()
            .filter(|candle| {
                candle.open_time >= 0
                    && candle.close.is_finite()
                    && candle.close > 0.0
                    && candle.open_time.saturating_add(candle.timeframe.nanos()) <= crate::now_ns()
            })
            .map(|candle| (candle.open_time, candle))
            .collect();
        indexed.push((symbol, by_time));
    }

    let Some((_, first)) = indexed.first() else {
        return (Vec::new(), 0);
    };
    let shared_times: BTreeSet<i64> = first
        .keys()
        .copied()
        .filter(|timestamp| {
            indexed
                .iter()
                .skip(1)
                .all(|(_, series)| series.contains_key(timestamp))
        })
        .collect();
    let aligned = indexed
        .into_iter()
        .map(|(symbol, candles)| {
            let rows = shared_times
                .iter()
                .filter_map(|timestamp| candles.get(timestamp).cloned())
                .collect();
            (symbol, rows)
        })
        .collect();
    let count = shared_times.len();
    (aligned, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candle(symbol: &str, timeframe: Timeframe, open_time: i64, close: f64) -> Candle {
        Candle {
            symbol: symbol.to_string(),
            timeframe,
            open_time,
            open: close,
            high: close,
            low: close,
            close,
            volume: 1.0,
            buy_volume: 0.5,
            sell_volume: 0.5,
        }
    }

    #[test]
    fn aligns_only_exact_timestamps_in_chronological_order() {
        let timeframe = Timeframe::H1;
        let width = timeframe.nanos();
        let (aligned, count) = align_series(vec![
            (
                "A".to_string(),
                (0..40)
                    .map(|index| candle("A", timeframe, index * width, 100.0 + index as f64))
                    .collect(),
            ),
            (
                "B".to_string(),
                (2..42)
                    .map(|index| candle("B", timeframe, index * width, 200.0 + index as f64))
                    .collect(),
            ),
        ]);
        assert_eq!(count, 38);
        assert_eq!(aligned[0].1.first().unwrap().open_time, 2 * width);
        assert_eq!(aligned[1].1.last().unwrap().open_time, 39 * width);
    }

    #[test]
    fn symbol_parser_deduplicates_before_enforcing_pair_count() {
        assert_eq!(
            parse_symbols("alpaca:aapl, ALPACA:AAPL, OANDA:EUR_USD").unwrap(),
            vec!["ALPACA:AAPL", "OANDA:EUR_USD"]
        );
        assert!(parse_symbols("BTCUSDT,BTCUSDT").is_err());
    }
}
