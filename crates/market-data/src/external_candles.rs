//! Historical candles from optional Alpaca and OANDA accounts.
//!
//! Alpaca is pinned to its free IEX feed. OANDA uses its free practice API.
//! Neither provider supplies aggressor-side volume, so candle volume is only
//! direction-attributed for compatibility; it must not be read as measured
//! delta or tick-level order flow. Alpaca crypto pairs are live-stream-only in
//! this adapter; the REST candle client supports stock symbols.

use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use analytics_core::{Candle, Timeframe};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;

use crate::MarketDataError;

const ALPACA_DATA_URL: &str = "https://data.alpaca.markets/v2";
const OANDA_PRACTICE_URL: &str = "https://api-fxpractice.oanda.com/v3";
const MAX_ALPACA_PAGE: usize = 10_000;

/// Provider instruments and any reasons their universes were unavailable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalScanUniverse {
    /// Alpaca instruments in the form `ALPACA:AAPL`.
    pub alpaca: Vec<String>,
    /// OANDA instruments in the form `OANDA:EUR_USD`.
    pub oanda: Vec<String>,
    /// Provider-listing caveats or failures.
    pub warnings: Vec<String>,
}

/// Optional Alpaca historical-data client, pinned to the free IEX feed.
#[derive(Clone)]
pub struct AlpacaClient {
    client: reqwest::Client,
    api_key: String,
    api_secret: String,
    data_url: String,
}

impl fmt::Debug for AlpacaClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AlpacaClient")
            .field("credentials_configured", &true)
            .field("data_url", &self.data_url)
            .finish()
    }
}

#[derive(Debug, Deserialize)]
struct AlpacaPage {
    #[serde(default)]
    bars: Vec<AlpacaBar>,
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AlpacaBar {
    t: String,
    o: f64,
    h: f64,
    l: f64,
    c: f64,
    v: f64,
}

#[derive(Debug, Deserialize)]
struct AlpacaAsset {
    symbol: String,
    status: String,
    tradable: bool,
    #[serde(rename = "class")]
    asset_class: String,
}

impl AlpacaClient {
    /// Read optional credentials from `ALPACA_API_KEY` and
    /// `ALPACA_API_SECRET`. A partial credential pair is an explicit error.
    pub fn from_env() -> Result<Option<Self>, MarketDataError> {
        let key = optional_env("ALPACA_API_KEY")?;
        let secret = optional_env("ALPACA_API_SECRET")?;
        match (key, secret) {
            (None, None) => Ok(None),
            (Some(key), Some(secret)) if !key.trim().is_empty() && !secret.trim().is_empty() => {
                Ok(Some(Self::new(key.trim(), secret.trim())))
            }
            _ => Err(MarketDataError::Normalization(
                "set both ALPACA_API_KEY and ALPACA_API_SECRET to enable Alpaca".to_string(),
            )),
        }
    }

    /// Create an Alpaca client using the production market-data endpoint.
    #[must_use]
    pub fn new(api_key: impl Into<String>, api_secret: impl Into<String>) -> Self {
        Self::at(ALPACA_DATA_URL, api_key, api_secret)
    }

    /// Create a client for an explicit endpoint, primarily for local tests.
    #[must_use]
    pub fn at(
        data_url: impl Into<String>,
        api_key: impl Into<String>,
        api_secret: impl Into<String>,
    ) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .expect("static HTTP client configuration is valid"),
            api_key: api_key.into(),
            api_secret: api_secret.into(),
            data_url: data_url.into().trim_end_matches('/').to_string(),
        }
    }

    pub(crate) fn streaming_credentials(&self) -> (String, String) {
        (self.api_key.clone(), self.api_secret.clone())
    }

    /// Fetch IEX candles for `[from_ns, to_ns)`, following Alpaca pagination.
    pub async fn candles(
        &self,
        symbol: &str,
        timeframe: Timeframe,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<Candle>, MarketDataError> {
        let symbol = normalize_alpaca_symbol(symbol)?;
        let interval = alpaca_timeframe(timeframe)?;
        let mut page_token: Option<String> = None;
        let mut seen_tokens = HashSet::new();
        let mut candles = Vec::new();

        loop {
            let mut request = self
                .client
                .get(format!("{}/stocks/{symbol}/bars", self.data_url))
                .header("APCA-API-KEY-ID", &self.api_key)
                .header("APCA-API-SECRET-KEY", &self.api_secret)
                .query(&[
                    ("timeframe", interval),
                    ("start", timestamp_rfc3339(from_ns)?.as_str()),
                    ("end", timestamp_rfc3339(to_ns)?.as_str()),
                    ("limit", MAX_ALPACA_PAGE.to_string().as_str()),
                    ("feed", "iex"),
                ]);
            if let Some(token) = &page_token {
                request = request.query(&[("page_token", token)]);
            }
            let page: AlpacaPage = request
                .send()
                .await
                .map_err(|error| {
                    MarketDataError::Transport(format!("Alpaca bars request failed: {error}"))
                })?
                .error_for_status()
                .map_err(|error| {
                    MarketDataError::Transport(format!("Alpaca bars HTTP error: {error}"))
                })?
                .json()
                .await
                .map_err(|error| {
                    MarketDataError::Normalization(format!(
                        "Alpaca bars response could not be decoded: {error}"
                    ))
                })?;

            candles.extend(
                page.bars
                    .into_iter()
                    .map(|bar| alpaca_bar_to_candle(symbol, timeframe, bar))
                    .collect::<Result<Vec<_>, _>>()?,
            );
            match page.next_page_token {
                Some(token) if !token.is_empty() => {
                    if !seen_tokens.insert(token.clone()) {
                        return Err(MarketDataError::Normalization(
                            "Alpaca repeated a pagination token".to_string(),
                        ));
                    }
                    page_token = Some(token);
                }
                _ => break,
            }
        }

        Ok(sort_and_deduplicate(candles))
    }

    /// List active, tradable US equities available to the account.
    pub async fn listed_symbols(&self) -> Result<Vec<String>, MarketDataError> {
        let assets: Vec<AlpacaAsset> = self
            .client
            .get(format!("{}/assets", self.data_url))
            .header("APCA-API-KEY-ID", &self.api_key)
            .header("APCA-API-SECRET-KEY", &self.api_secret)
            .query(&[("status", "active"), ("asset_class", "us_equity")])
            .send()
            .await
            .map_err(|error| {
                MarketDataError::Transport(format!("Alpaca assets request failed: {error}"))
            })?
            .error_for_status()
            .map_err(|error| {
                MarketDataError::Transport(format!("Alpaca assets HTTP error: {error}"))
            })?
            .json()
            .await
            .map_err(|error| {
                MarketDataError::Normalization(format!(
                    "Alpaca assets response could not be decoded: {error}"
                ))
            })?;

        let mut symbols = assets
            .into_iter()
            .filter(|asset| {
                asset.status == "active" && asset.tradable && asset.asset_class == "us_equity"
            })
            .map(|asset| {
                normalize_alpaca_symbol(&asset.symbol).map(|symbol| format!("ALPACA:{symbol}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        symbols.sort();
        symbols.dedup();
        Ok(symbols)
    }
}

fn optional_env(name: &str) -> Result<Option<String>, MarketDataError> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(MarketDataError::Normalization(format!(
            "could not read {name}: {error}"
        ))),
    }
}

/// Optional OANDA practice-account historical-data client.
#[derive(Clone)]
pub struct OandaClient {
    client: reqwest::Client,
    token: String,
    rest_url: String,
    account_id: Option<String>,
}

impl fmt::Debug for OandaClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OandaClient")
            .field("credentials_configured", &true)
            .field("account_configured", &self.account_id.is_some())
            .field("rest_url", &self.rest_url)
            .finish()
    }
}

#[derive(Debug, Deserialize)]
struct OandaResponse {
    #[serde(default)]
    candles: Vec<OandaCandle>,
}

#[derive(Debug, Deserialize)]
struct OandaInstrumentsResponse {
    #[serde(default)]
    instruments: Vec<OandaInstrument>,
}

#[derive(Debug, Deserialize)]
struct OandaInstrument {
    name: String,
    #[serde(rename = "type")]
    instrument_type: String,
}

#[derive(Debug, Deserialize)]
struct OandaCandle {
    time: String,
    complete: bool,
    #[serde(rename = "volume")]
    _price_count: f64,
    mid: Option<OandaMid>,
}

#[derive(Debug, Deserialize)]
struct OandaMid {
    o: String,
    h: String,
    l: String,
    c: String,
}

impl OandaClient {
    /// Read optional practice credentials from `OANDA_API_TOKEN` and
    /// `OANDA_ACCOUNT_ID`. The token alone enables explicit candle reads; the
    /// account id is also required for instrument discovery.
    pub fn from_env() -> Result<Option<Self>, MarketDataError> {
        let token = optional_env("OANDA_API_TOKEN")?;
        let account_id = optional_env("OANDA_ACCOUNT_ID")?;
        match (token, account_id) {
            (None, None) => Ok(None),
            (None, Some(_)) => Err(MarketDataError::Normalization(
                "OANDA_ACCOUNT_ID requires OANDA_API_TOKEN".to_string(),
            )),
            (Some(token), _) if token.trim().is_empty() => Err(MarketDataError::Normalization(
                "OANDA_API_TOKEN must not be empty".to_string(),
            )),
            (Some(token), account_id) => {
                let mut client = Self::new(token.trim());
                if let Some(account_id) = account_id {
                    if account_id.trim().is_empty() {
                        return Err(MarketDataError::Normalization(
                            "OANDA_ACCOUNT_ID must not be empty".to_string(),
                        ));
                    }
                    client.account_id = Some(account_id.trim().to_string());
                }
                Ok(Some(client))
            }
        }
    }

    /// Create a client against OANDA's free practice endpoint.
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self::at(OANDA_PRACTICE_URL, token)
    }

    /// Create a client for an explicit endpoint, primarily for local tests.
    #[must_use]
    pub fn at(rest_url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .expect("static HTTP client configuration is valid"),
            token: token.into(),
            rest_url: rest_url.into().trim_end_matches('/').to_string(),
            account_id: None,
        }
    }

    /// Set the account whose available currency instruments define the scan
    /// universe.
    #[must_use]
    pub fn with_account_id(mut self, account_id: impl Into<String>) -> Self {
        self.account_id = Some(account_id.into());
        self
    }

    pub(crate) fn streaming_config(&self) -> Option<(String, String, String)> {
        self.account_id.as_ref().map(|account_id| {
            let stream_url = self
                .rest_url
                .replace("api-fxpractice.", "stream-fxpractice.")
                .replace("api-fxtrade.", "stream-fxtrade.");
            (stream_url, self.token.clone(), account_id.clone())
        })
    }

    /// Fetch completed mid-price candles for `[from_ns, to_ns)`.
    pub async fn candles(
        &self,
        instrument: &str,
        timeframe: Timeframe,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<Candle>, MarketDataError> {
        let instrument = normalize_oanda_instrument(instrument)?;
        let granularity = oanda_timeframe(timeframe)?;
        let response: OandaResponse = self
            .client
            .get(format!(
                "{}/instruments/{instrument}/candles",
                self.rest_url
            ))
            .bearer_auth(&self.token)
            .query(&[
                ("granularity", granularity),
                ("from", timestamp_rfc3339(from_ns)?.as_str()),
                ("to", timestamp_rfc3339(to_ns)?.as_str()),
                ("price", "M"),
            ])
            .send()
            .await
            .map_err(|error| {
                MarketDataError::Transport(format!("OANDA candles request failed: {error}"))
            })?
            .error_for_status()
            .map_err(|error| {
                MarketDataError::Transport(format!("OANDA candles HTTP error: {error}"))
            })?
            .json()
            .await
            .map_err(|error| {
                MarketDataError::Normalization(format!(
                    "OANDA candles response could not be decoded: {error}"
                ))
            })?;

        response
            .candles
            .into_iter()
            .filter(|candle| candle.complete)
            .map(|candle| oanda_candle_to_candle(&instrument, timeframe, candle))
            .collect::<Result<Vec<_>, _>>()
            .map(sort_and_deduplicate)
    }

    /// List currency instruments available to the configured account.
    ///
    /// `None` means no account id was supplied; explicit candle reads still
    /// work, but provider-wide discovery cannot be performed.
    pub async fn listed_symbols(&self) -> Result<Option<Vec<String>>, MarketDataError> {
        let Some(account_id) = &self.account_id else {
            return Ok(None);
        };
        if account_id.is_empty()
            || !account_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(MarketDataError::Normalization(
                "OANDA account id contains unsupported characters".to_string(),
            ));
        }

        let response: OandaInstrumentsResponse = self
            .client
            .get(format!(
                "{}/accounts/{account_id}/instruments",
                self.rest_url
            ))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|error| {
                MarketDataError::Transport(format!("OANDA instruments request failed: {error}"))
            })?
            .error_for_status()
            .map_err(|error| {
                MarketDataError::Transport(format!("OANDA instruments HTTP error: {error}"))
            })?
            .json()
            .await
            .map_err(|error| {
                MarketDataError::Normalization(format!(
                    "OANDA instruments response could not be decoded: {error}"
                ))
            })?;

        let mut symbols = response
            .instruments
            .into_iter()
            .filter(|instrument| instrument.instrument_type == "CURRENCY")
            .map(|instrument| {
                normalize_oanda_instrument(&instrument.name).map(|symbol| format!("OANDA:{symbol}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        symbols.sort();
        symbols.dedup();
        Ok(Some(symbols))
    }
}

fn alpaca_timeframe(timeframe: Timeframe) -> Result<&'static str, MarketDataError> {
    match timeframe {
        Timeframe::M1 => Ok("1Min"),
        Timeframe::M5 => Ok("5Min"),
        Timeframe::M15 => Ok("15Min"),
        Timeframe::M30 => Ok("30Min"),
        Timeframe::H1 => Ok("1Hour"),
        Timeframe::H2 => Ok("2Hour"),
        Timeframe::H4 => Ok("4Hour"),
        Timeframe::D1 => Ok("1Day"),
        _ => Err(MarketDataError::Normalization(format!(
            "Alpaca does not provide native {timeframe} bars"
        ))),
    }
}

fn oanda_timeframe(timeframe: Timeframe) -> Result<&'static str, MarketDataError> {
    match timeframe {
        Timeframe::M1 => Ok("M1"),
        Timeframe::M3 => Ok("M3"),
        Timeframe::M5 => Ok("M5"),
        Timeframe::M15 => Ok("M15"),
        Timeframe::M30 => Ok("M30"),
        Timeframe::H1 => Ok("H1"),
        Timeframe::H2 => Ok("H2"),
        Timeframe::H4 => Ok("H4"),
        Timeframe::H6 => Ok("H6"),
        Timeframe::H8 => Ok("H8"),
        Timeframe::H12 => Ok("H12"),
        Timeframe::D1 => Ok("D"),
        Timeframe::W1 => Ok("W"),
        _ => Err(MarketDataError::Normalization(format!(
            "OANDA does not provide native {timeframe} bars"
        ))),
    }
}

fn normalize_alpaca_symbol(symbol: &str) -> Result<&str, MarketDataError> {
    let valid = !symbol.is_empty()
        && symbol.len() <= 20
        && symbol
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'));
    if valid {
        Ok(symbol)
    } else {
        Err(MarketDataError::Normalization(
            "Alpaca symbol must contain only ASCII letters, digits, `.` or `-`".to_string(),
        ))
    }
}

fn normalize_oanda_instrument(symbol: &str) -> Result<String, MarketDataError> {
    let normalized = symbol.to_ascii_uppercase();
    let instrument = if normalized.contains('_') {
        normalized
    } else if normalized.len() == 6 && normalized.bytes().all(|byte| byte.is_ascii_uppercase()) {
        format!("{}_{}", &normalized[..3], &normalized[3..])
    } else {
        return Err(MarketDataError::Normalization(
            "OANDA instrument must be a currency pair such as EUR_USD or EURUSD".to_string(),
        ));
    };
    if instrument.len() == 7
        && instrument.bytes().enumerate().all(|(index, byte)| {
            index == 3 && byte == b'_' || index != 3 && byte.is_ascii_uppercase()
        })
    {
        Ok(instrument)
    } else {
        Err(MarketDataError::Normalization(
            "OANDA instrument must use the six-letter `AAA_BBB` currency-pair format".to_string(),
        ))
    }
}

fn timestamp_rfc3339(timestamp_ns: i64) -> Result<String, MarketDataError> {
    let seconds = timestamp_ns.div_euclid(1_000_000_000);
    let nanos = u32::try_from(timestamp_ns.rem_euclid(1_000_000_000))
        .expect("euclidean remainder is within u32");
    DateTime::<Utc>::from_timestamp(seconds, nanos)
        .map(|timestamp| timestamp.to_rfc3339_opts(SecondsFormat::Nanos, true))
        .ok_or_else(|| {
            MarketDataError::Normalization(format!(
                "timestamp {timestamp_ns} is outside the supported UTC range"
            ))
        })
}

fn parse_timestamp_ns(timestamp: &str, provider: &str) -> Result<i64, MarketDataError> {
    DateTime::parse_from_rfc3339(timestamp)
        .map_err(|error| {
            MarketDataError::Normalization(format!(
                "{provider} timestamp `{timestamp}` is invalid: {error}"
            ))
        })?
        .timestamp_nanos_opt()
        .ok_or_else(|| {
            MarketDataError::Normalization(format!(
                "{provider} timestamp `{timestamp}` is outside the supported range"
            ))
        })
}

fn alpaca_bar_to_candle(
    symbol: &str,
    timeframe: Timeframe,
    bar: AlpacaBar,
) -> Result<Candle, MarketDataError> {
    let open_time = parse_timestamp_ns(&bar.t, "Alpaca")?;
    candle_from_ohlcv(
        symbol, timeframe, open_time, bar.o, bar.h, bar.l, bar.c, bar.v, "Alpaca",
    )
}

fn oanda_candle_to_candle(
    instrument: &str,
    timeframe: Timeframe,
    candle: OandaCandle,
) -> Result<Candle, MarketDataError> {
    let mid = candle.mid.ok_or_else(|| {
        MarketDataError::Normalization(format!(
            "OANDA completed candle for {instrument} omitted mid prices"
        ))
    })?;
    let parse = |value: &str| {
        value.parse::<f64>().map_err(|error| {
            MarketDataError::Normalization(format!(
                "OANDA returned invalid price `{value}` for {instrument}: {error}"
            ))
        })
    };
    candle_from_ohlcv(
        instrument,
        timeframe,
        parse_timestamp_ns(&candle.time, "OANDA")?,
        parse(&mid.o)?,
        parse(&mid.h)?,
        parse(&mid.l)?,
        parse(&mid.c)?,
        // OANDA's candle `volume` is a quote-price count, not traded volume.
        // Do not feed that activity proxy into volume-based analytics.
        0.0,
        "OANDA",
    )
}

#[allow(clippy::too_many_arguments)]
fn candle_from_ohlcv(
    symbol: &str,
    timeframe: Timeframe,
    open_time: i64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: f64,
    provider: &str,
) -> Result<Candle, MarketDataError> {
    if ![open, high, low, close, volume]
        .iter()
        .all(|value| value.is_finite())
        || open <= 0.0
        || high <= 0.0
        || low <= 0.0
        || close <= 0.0
        || volume < 0.0
        || high < low
        || high < open.max(close)
        || low > open.min(close)
    {
        return Err(MarketDataError::Normalization(format!(
            "{provider} returned invalid OHLCV values for {symbol}"
        )));
    }
    let (buy_volume, sell_volume) = if close >= open {
        (volume, 0.0)
    } else {
        (0.0, volume)
    };
    Ok(Candle {
        symbol: symbol.to_string(),
        timeframe,
        open_time,
        open,
        high,
        low,
        close,
        volume,
        buy_volume,
        sell_volume,
    })
}

fn sort_and_deduplicate(mut candles: Vec<Candle>) -> Vec<Candle> {
    candles.sort_by_key(|candle| candle.open_time);
    candles.dedup_by_key(|candle| candle.open_time);
    candles
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    fn mock_server(responses: Vec<String>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let mut requests = Vec::with_capacity(responses.len());
            for body in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    request.push_str(&line);
                }
                requests.push(request);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
                stream.flush().unwrap();
            }
            requests
        });
        (format!("http://{address}"), worker)
    }

    #[test]
    fn provider_timeframes_are_explicit_and_unsupported_frames_fail() {
        assert_eq!(alpaca_timeframe(Timeframe::M1).unwrap(), "1Min");
        assert!(alpaca_timeframe(Timeframe::M3).is_err());
        assert_eq!(oanda_timeframe(Timeframe::H8).unwrap(), "H8");
        assert!(oanda_timeframe(Timeframe::D3).is_err());
    }

    #[test]
    fn namespaced_provider_instruments_are_safe_and_normalized() {
        assert_eq!(normalize_alpaca_symbol("BRK.B").unwrap(), "BRK.B");
        assert_eq!(normalize_oanda_instrument("eurusd").unwrap(), "EUR_USD");
        assert_eq!(normalize_oanda_instrument("EUR_USD").unwrap(), "EUR_USD");
        assert!(normalize_alpaca_symbol("../bars").is_err());
        assert!(normalize_oanda_instrument("EUR_USD/../accounts").is_err());
    }

    #[test]
    fn provider_candle_conversion_does_not_invent_measured_delta() {
        let candle = candle_from_ohlcv(
            "AAPL",
            Timeframe::M1,
            1_700_000_000_000_000_000,
            100.0,
            102.0,
            99.0,
            101.0,
            20.0,
            "test provider",
        )
        .unwrap();
        assert_eq!(candle.buy_volume, 20.0);
        assert_eq!(candle.sell_volume, 0.0);
        assert!(candle_from_ohlcv(
            "AAPL",
            Timeframe::M1,
            1_700_000_000_000_000_000,
            100.0,
            98.0,
            99.0,
            101.0,
            20.0,
            "test provider",
        )
        .is_err());
    }

    #[test]
    fn timestamp_round_trips_to_utc_nanoseconds() {
        let ns = 1_700_000_000_123_456_789;
        let timestamp = timestamp_rfc3339(ns).unwrap();
        assert_eq!(parse_timestamp_ns(&timestamp, "test").unwrap(), ns);
    }

    #[tokio::test]
    async fn alpaca_requests_iex_and_follows_page_tokens() {
        let (url, server) = mock_server(vec![
            r#"{"bars":[{"t":"2024-01-02T14:30:00Z","o":100,"h":102,"l":99,"c":101,"v":20}],"next_page_token":"next"}"#.into(),
            r#"{"bars":[{"t":"2024-01-02T14:31:00Z","o":101,"h":103,"l":100,"c":102,"v":15}]}"#.into(),
        ]);
        let client = AlpacaClient::at(&url, "test-key", "test-secret");
        let from = parse_timestamp_ns("2024-01-02T14:30:00Z", "test").unwrap();
        let to = parse_timestamp_ns("2024-01-02T14:32:00Z", "test").unwrap();

        let candles = client
            .candles("AAPL", Timeframe::M1, from, to)
            .await
            .unwrap();
        let requests = server.join().unwrap();
        let first_request = requests[0].to_ascii_lowercase();

        assert_eq!(candles.len(), 2);
        assert!(requests[0].contains("/stocks/AAPL/bars?"));
        assert!(requests[0].contains("feed=iex"));
        assert!(first_request.contains("apca-api-key-id: test-key"));
        assert!(first_request.contains("apca-api-secret-key: test-secret"));
        assert!(requests[1].contains("page_token=next"));
    }

    #[tokio::test]
    async fn oanda_requests_mid_prices_and_discards_quote_counts() {
        let (url, server) = mock_server(vec![
            r#"{"candles":[{"time":"2024-01-02T14:30:00Z","complete":true,"volume":7,"mid":{"o":"1.1","h":"1.2","l":"1.0","c":"1.15"}},{"time":"2024-01-02T14:35:00Z","complete":false,"volume":3,"mid":{"o":"1.15","h":"1.2","l":"1.1","c":"1.18"}}]}"#.into(),
        ]);
        let client = OandaClient::at(&url, "test-token");
        let from = parse_timestamp_ns("2024-01-02T14:30:00Z", "test").unwrap();
        let to = parse_timestamp_ns("2024-01-02T14:40:00Z", "test").unwrap();

        let candles = client
            .candles("EURUSD", Timeframe::M5, from, to)
            .await
            .unwrap();
        let requests = server.join().unwrap();
        let first_request = requests[0].to_ascii_lowercase();

        assert_eq!(candles.len(), 1);
        assert_eq!(candles[0].symbol, "EUR_USD");
        assert_eq!(candles[0].volume, 0.0);
        assert!(requests[0].contains("/instruments/EUR_USD/candles?"));
        assert!(requests[0].contains("granularity=M5"));
        assert!(requests[0].contains("price=M"));
        assert!(first_request.contains("authorization: bearer test-token"));
    }

    #[tokio::test]
    async fn alpaca_discovery_keeps_only_active_tradable_equities() {
        let (url, server) = mock_server(vec![
            r#"[{"symbol":"AAPL","status":"active","tradable":true,"class":"us_equity"},{"symbol":"HALTED","status":"inactive","tradable":true,"class":"us_equity"},{"symbol":"NOTRADE","status":"active","tradable":false,"class":"us_equity"},{"symbol":"BTCUSD","status":"active","tradable":true,"class":"crypto"}]"#.into(),
        ]);
        let client = AlpacaClient::at(&url, "test-key", "test-secret");

        let symbols = client.listed_symbols().await.unwrap();
        let requests = server.join().unwrap();

        assert_eq!(symbols, vec!["ALPACA:AAPL"]);
        assert!(requests[0].contains("/assets?"));
        assert!(requests[0].contains("asset_class=us_equity"));
    }

    #[tokio::test]
    async fn oanda_discovery_is_account_scoped_and_limits_to_currency_pairs() {
        let (url, server) = mock_server(vec![
            r#"{"instruments":[{"name":"EUR_USD","type":"CURRENCY"},{"name":"XAU_USD","type":"CFD"}]}"#.into(),
        ]);
        let client = OandaClient::at(&url, "test-token").with_account_id("101-001-123");

        let symbols = client.listed_symbols().await.unwrap().unwrap();
        let requests = server.join().unwrap();

        assert_eq!(symbols, vec!["OANDA:EUR_USD"]);
        assert!(requests[0].contains("/accounts/101-001-123/instruments"));
        assert!(requests[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer test-token"));
    }
}
