//! Public Deribit options positioning snapshots.
//!
//! The public REST API requires no credentials. Open interest is delayed by
//! eight hours, so these chains are context, not live dealer positioning.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use analytics_core::{OptionStrike, OptionsChain};
use serde::Deserialize;
use tokio::sync::Mutex;

use crate::MarketDataError;

const DERIBIT_REST_URL: &str = "https://www.deribit.com/api/v2";
const CACHE_TTL: Duration = Duration::from_secs(30);

/// Documented delay on Deribit option open-interest summaries.
pub const OPEN_INTEREST_DELAY_SECONDS: u64 = 8 * 60 * 60;

/// Deribit settlement currency supported for a common crypto ticker.
#[must_use]
pub fn currency_for_symbol(symbol: &str) -> Option<&'static str> {
    let parsed = crate::broker::VenueSymbol::parse(symbol);
    match parsed.symbol.to_ascii_uppercase().as_str() {
        "BTC" | "BTCUSD" | "BTCUSDT" | "BTC-PERPETUAL" => Some("BTC"),
        "ETH" | "ETHUSD" | "ETHUSDT" | "ETH-PERPETUAL" => Some("ETH"),
        _ => None,
    }
}

/// Public options market-data client.
#[derive(Debug, Clone)]
pub struct DeribitOptionsClient {
    client: reqwest::Client,
    rest_url: String,
    cache: Arc<Mutex<HashMap<String, (Instant, Vec<OptionsChain>)>>>,
    last_request: Arc<Mutex<Option<Instant>>>,
}

#[derive(Debug, Deserialize)]
struct Instrument {
    instrument_name: String,
    expiration_timestamp: i64,
    strike: f64,
    option_type: String,
    #[serde(default = "active_by_default")]
    is_active: bool,
}

fn active_by_default() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct BookSummary {
    instrument_name: String,
    volume: Option<f64>,
    open_interest: Option<f64>,
    mark_iv: Option<f64>,
    underlying_price: Option<f64>,
}

impl DeribitOptionsClient {
    /// Create a client for Deribit's public production endpoint.
    #[must_use]
    pub fn new() -> Self {
        Self::at(DERIBIT_REST_URL)
    }

    /// Create a client for an explicit endpoint, primarily for local tests.
    #[must_use]
    pub fn at(rest_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .expect("static HTTP client configuration is valid"),
            rest_url: rest_url.into().trim_end_matches('/').to_string(),
            cache: Arc::new(Mutex::new(HashMap::new())),
            last_request: Arc::new(Mutex::new(None)),
        }
    }

    /// Fetch current public option chains for a settlement currency.
    ///
    /// A short in-process cache prevents repeated calls from exceeding
    /// Deribit's one-request-per-second instrument-list limit.
    pub async fn chains(&self, currency: &str) -> Result<Vec<OptionsChain>, MarketDataError> {
        let currency = currency.trim().to_ascii_uppercase();
        if currency.len() < 2
            || currency.len() > 5
            || !currency.bytes().all(|b| b.is_ascii_uppercase())
        {
            return Err(MarketDataError::Normalization(
                "Deribit currency must contain 2-5 ASCII letters".to_string(),
            ));
        }
        {
            let cache = self.cache.lock().await;
            if let Some((saved_at, chains)) = cache.get(&currency) {
                if saved_at.elapsed() < CACHE_TTL {
                    return Ok(chains.clone());
                }
            }
        }

        let instruments: Vec<Instrument> = self
            .get_result(
                "public/get_instruments",
                &[
                    ("currency", currency.clone()),
                    ("kind", "option".into()),
                    ("expired", "false".into()),
                ],
            )
            .await?;
        let summaries: Vec<BookSummary> = self
            .get_result(
                "public/get_book_summary_by_currency",
                &[("currency", currency.clone()), ("kind", "option".into())],
            )
            .await?;
        let chains = build_chains(&currency, &instruments, &summaries)?;
        self.cache
            .lock()
            .await
            .insert(currency, (Instant::now(), chains.clone()));
        Ok(chains)
    }

    async fn get_result<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        params: &[(&str, String)],
    ) -> Result<T, MarketDataError> {
        {
            let mut last_request = self.last_request.lock().await;
            if let Some(last) = *last_request {
                let elapsed = last.elapsed();
                if elapsed < Duration::from_secs(1) {
                    tokio::time::sleep(Duration::from_secs(1) - elapsed).await;
                }
            }
            *last_request = Some(Instant::now());
        }
        let body: serde_json::Value = self
            .client
            .get(format!("{}/{method}", self.rest_url))
            .query(params)
            .send()
            .await
            .map_err(|error| {
                MarketDataError::Transport(format!("Deribit {method} request failed: {error}"))
            })?
            .error_for_status()
            .map_err(|error| {
                MarketDataError::Transport(format!("Deribit {method} HTTP error: {error}"))
            })?
            .json()
            .await
            .map_err(|error| {
                MarketDataError::Normalization(format!(
                    "Deribit {method} response could not be decoded: {error}"
                ))
            })?;
        if let Some(error) = body.get("error") {
            return Err(MarketDataError::Normalization(format!(
                "Deribit {method} returned an error: {error}"
            )));
        }
        let result = body.get("result").cloned().ok_or_else(|| {
            MarketDataError::Normalization(format!("Deribit {method} response omitted `result`"))
        })?;
        serde_json::from_value(result).map_err(|error| {
            MarketDataError::Normalization(format!(
                "Deribit {method} result has an unexpected shape: {error}"
            ))
        })
    }
}

impl Default for DeribitOptionsClient {
    fn default() -> Self {
        Self::new()
    }
}

fn build_chains(
    currency: &str,
    instruments: &[Instrument],
    summaries: &[BookSummary],
) -> Result<Vec<OptionsChain>, MarketDataError> {
    let active: HashMap<_, _> = instruments
        .iter()
        .filter(|instrument| {
            instrument.is_active
                && instrument.strike.is_finite()
                && instrument.strike > 0.0
                && instrument.expiration_timestamp > 0
        })
        .map(|instrument| (instrument.instrument_name.as_str(), instrument))
        .collect();
    let spot = summaries
        .iter()
        .filter_map(|summary| summary.underlying_price)
        .find(|price| price.is_finite() && *price > 0.0)
        .ok_or_else(|| {
            MarketDataError::Normalization(format!(
                "Deribit returned no valid underlying price for {currency} options"
            ))
        })?;
    let mut grouped: BTreeMap<i64, Vec<OptionStrike>> = BTreeMap::new();

    for summary in summaries {
        let Some(instrument) = active.get(summary.instrument_name.as_str()) else {
            continue;
        };
        let expiry_ns = instrument
            .expiration_timestamp
            .checked_mul(1_000_000)
            .ok_or_else(|| {
                MarketDataError::Normalization(format!(
                    "Deribit expiry timestamp overflow for {}",
                    instrument.instrument_name
                ))
            })?;
        let strikes = grouped.entry(expiry_ns).or_default();
        let strike = if let Some(strike) = strikes
            .iter_mut()
            .find(|strike| strike.strike == instrument.strike)
        {
            strike
        } else {
            strikes.push(OptionStrike {
                strike: instrument.strike,
                call_open_interest: 0.0,
                put_open_interest: 0.0,
                call_volume: 0.0,
                put_volume: 0.0,
                call_iv: None,
                put_iv: None,
            });
            strikes.last_mut().expect("a strike was just inserted")
        };
        let open_interest = summary.open_interest.unwrap_or(0.0).max(0.0);
        let volume = summary.volume.unwrap_or(0.0).max(0.0);
        let mark_iv = summary
            .mark_iv
            .filter(|iv| iv.is_finite() && *iv >= 0.0)
            .map(|iv| iv / 100.0);
        match instrument.option_type.as_str() {
            "call" => {
                strike.call_open_interest += open_interest;
                strike.call_volume += volume;
                strike.call_iv = mark_iv;
            }
            "put" => {
                strike.put_open_interest += open_interest;
                strike.put_volume += volume;
                strike.put_iv = mark_iv;
            }
            other => {
                return Err(MarketDataError::Normalization(format!(
                    "Deribit option {} has unknown option type `{other}`",
                    instrument.instrument_name
                )));
            }
        }
    }

    Ok(grouped
        .into_iter()
        .map(|(expiry_ns, strikes)| OptionsChain {
            symbol: currency.to_string(),
            expiry_ns,
            spot,
            strikes,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instruments() -> Vec<Instrument> {
        [
            ("BTC-01JAN30-90000-C", 90_000.0, "call"),
            ("BTC-01JAN30-90000-P", 90_000.0, "put"),
            ("BTC-01JAN30-100000-C", 100_000.0, "call"),
            ("BTC-01JAN30-100000-P", 100_000.0, "put"),
            ("BTC-01JAN30-110000-C", 110_000.0, "call"),
            ("BTC-01JAN30-110000-P", 110_000.0, "put"),
        ]
        .into_iter()
        .map(|(instrument_name, strike, option_type)| Instrument {
            instrument_name: instrument_name.to_string(),
            expiration_timestamp: 1_893_456_000_000,
            strike,
            option_type: option_type.to_string(),
            is_active: true,
        })
        .collect()
    }

    fn summaries(instruments: &[Instrument]) -> Vec<BookSummary> {
        instruments
            .iter()
            .map(|instrument| BookSummary {
                instrument_name: instrument.instrument_name.clone(),
                volume: Some(2.0),
                open_interest: Some(10.0),
                mark_iv: Some(80.0),
                underlying_price: Some(100_000.0),
            })
            .collect()
    }

    #[test]
    fn book_summaries_build_one_chain_per_expiry() {
        let instruments = instruments();
        let chains = build_chains("BTC", &instruments, &summaries(&instruments)).unwrap();

        assert_eq!(chains.len(), 1);
        assert_eq!(chains[0].strikes.len(), 3);
        assert_eq!(chains[0].spot, 100_000.0);
        assert_eq!(chains[0].strikes[1].call_open_interest, 10.0);
        assert_eq!(chains[0].strikes[1].put_open_interest, 10.0);
        assert_eq!(chains[0].strikes[1].call_iv, Some(0.8));
    }

    #[test]
    fn inactive_instruments_are_not_added_to_the_chain() {
        let mut instruments = instruments();
        instruments[0].is_active = false;
        let chains = build_chains("BTC", &instruments, &summaries(&instruments)).unwrap();

        assert_eq!(chains[0].strikes.len(), 3);
        assert_eq!(chains[0].strikes[0].call_open_interest, 0.0);
    }

    #[test]
    fn missing_underlying_price_is_an_explicit_error() {
        let instruments = instruments();
        let mut summaries = summaries(&instruments);
        for summary in &mut summaries {
            summary.underlying_price = None;
        }
        assert!(build_chains("BTC", &instruments, &summaries).is_err());
    }

    #[test]
    fn currency_routing_accepts_namespaced_btc_and_eth_only() {
        assert_eq!(currency_for_symbol("BINANCE:BTCUSDT"), Some("BTC"));
        assert_eq!(currency_for_symbol("ETHUSD"), Some("ETH"));
        assert_eq!(currency_for_symbol("OANDA:EUR_USD"), None);
    }
}
