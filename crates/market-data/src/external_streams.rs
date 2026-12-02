//! Live provider trade prints, quotes and available depth streams.
//!
//! Alpaca stock IEX provides trades and best quotes; its crypto stream provides
//! trades, quotes and an incremental order book. OANDA exposes a capped
//! broker-pricing stream with liquidity levels, not a consolidated FX book or
//! individual executed trades.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use analytics_core::{
    OrderBookLevel, OrderBookSnapshot, ProviderQuoteKind, ProviderQuoteSnapshot, ProviderTick, Side,
};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

use crate::bus::MarketBusRegistry;
use crate::external_candles::{AlpacaClient, OandaClient};
use crate::MarketDataError;

const ALPACA_STOCK_STREAM: &str = "wss://stream.data.alpaca.markets/v2/iex";
const ALPACA_CRYPTO_STREAM: &str = "wss://stream.data.alpaca.markets/v1beta3/crypto/us";
const MAX_BOOK_LEVELS: usize = 500;
const MAX_OANDA_LINE_BYTES: usize = 1_048_576;

/// Dynamic subscriptions to the available Alpaca and OANDA live streams.
///
/// The manager opens at most one connection per Alpaca endpoint and one OANDA
/// pricing stream per process, avoiding per-symbol connection-limit failures.
#[derive(Clone, Default)]
pub struct ExternalStreamManager {
    alpaca_stocks: Option<mpsc::UnboundedSender<StreamCommand>>,
    alpaca_crypto: Option<mpsc::UnboundedSender<StreamCommand>>,
    oanda: Option<mpsc::UnboundedSender<StreamCommand>>,
    subscriptions: std::sync::Arc<std::sync::Mutex<HashMap<String, usize>>>,
}

#[derive(Debug)]
struct StreamCommand {
    symbol: String,
    subscribe: bool,
}

impl ExternalStreamManager {
    /// Start stream workers for configured clients.
    #[must_use]
    pub fn new(
        alpaca: Option<AlpacaClient>,
        oanda: Option<OandaClient>,
        buses: std::sync::Arc<MarketBusRegistry>,
    ) -> Self {
        let mut manager = Self::default();
        if let Some(client) = alpaca {
            let (key, secret) = client.streaming_credentials();
            let (stock_tx, stock_rx) = mpsc::unbounded_channel();
            let (crypto_tx, crypto_rx) = mpsc::unbounded_channel();
            tokio::spawn(run_alpaca_stream(
                AlpacaFeed::Stocks,
                key.clone(),
                secret.clone(),
                stock_rx,
                buses.clone(),
            ));
            tokio::spawn(run_alpaca_stream(
                AlpacaFeed::Crypto,
                key,
                secret,
                crypto_rx,
                buses.clone(),
            ));
            manager.alpaca_stocks = Some(stock_tx);
            manager.alpaca_crypto = Some(crypto_tx);
        }
        if let Some(client) = oanda {
            if let Some((url, token, account_id)) = client.streaming_config() {
                let (sender, receiver) = mpsc::unbounded_channel();
                tokio::spawn(run_oanda_stream(url, token, account_id, receiver, buses));
                manager.oanda = Some(sender);
            } else {
                info!("OANDA_API_TOKEN is set without OANDA_ACCOUNT_ID; live pricing stream is disabled");
            }
        }
        manager
    }

    /// Whether a live provider stream is configured for a symbol.
    #[must_use]
    pub fn supports(&self, symbol: &str) -> bool {
        if let Some(instrument) = symbol.strip_prefix("ALPACA:") {
            if instrument.contains('/') {
                self.alpaca_crypto.is_some()
            } else {
                self.alpaca_stocks.is_some()
            }
        } else if symbol.starts_with("OANDA:") {
            self.oanda.is_some()
        } else {
            false
        }
    }

    /// Subscribe the shared provider connections to one namespaced instrument.
    ///
    /// # Errors
    /// Returns an explicit error if the required provider stream is not
    /// configured or its worker has stopped.
    pub fn subscribe(&self, symbol: &str) -> Result<ExternalStreamSubscription, MarketDataError> {
        let (sender, instrument) = if let Some(instrument) = symbol.strip_prefix("ALPACA:") {
            let sender = if instrument.contains('/') {
                self.alpaca_crypto.as_ref()
            } else {
                self.alpaca_stocks.as_ref()
            }
            .ok_or_else(|| {
                MarketDataError::Transport("Alpaca live stream is not configured".to_string())
            })?;
            (sender, instrument)
        } else if let Some(instrument) = symbol.strip_prefix("OANDA:") {
            let sender = self.oanda.as_ref().ok_or_else(|| {
                MarketDataError::Transport(
                    "OANDA live pricing stream requires a configured account id".to_string(),
                )
            })?;
            (sender, instrument)
        } else {
            return Err(MarketDataError::Normalization(format!(
                "no external stream supports symbol `{symbol}`"
            )));
        };
        let mut subscriptions = self.subscriptions.lock().map_err(|_| {
            MarketDataError::Transport("external stream subscription lock is poisoned".to_string())
        })?;
        let count = subscriptions.get(symbol).copied().unwrap_or_default();
        if count == 0 {
            sender
                .send(StreamCommand {
                    symbol: instrument.to_string(),
                    subscribe: true,
                })
                .map_err(|error| {
                    MarketDataError::Transport(format!("external stream worker stopped: {error}"))
                })?;
        }
        subscriptions.insert(symbol.to_string(), count + 1);
        Ok(ExternalStreamSubscription {
            sender: sender.clone(),
            symbol: symbol.to_string(),
            instrument: instrument.to_string(),
            subscriptions: std::sync::Arc::clone(&self.subscriptions),
        })
    }
}

/// Keeps one provider instrument subscribed until its WebSocket consumer closes.
#[must_use = "keep the subscription alive while consuming the provider stream"]
pub struct ExternalStreamSubscription {
    sender: mpsc::UnboundedSender<StreamCommand>,
    symbol: String,
    instrument: String,
    subscriptions: std::sync::Arc<std::sync::Mutex<HashMap<String, usize>>>,
}

impl Drop for ExternalStreamSubscription {
    fn drop(&mut self) {
        let Ok(mut subscriptions) = self.subscriptions.lock() else {
            warn!(symbol = %self.symbol, "external stream subscription lock is poisoned during unsubscribe");
            return;
        };
        let Some(count) = subscriptions.get_mut(&self.symbol) else {
            return;
        };
        if *count > 1 {
            *count -= 1;
            return;
        }
        subscriptions.remove(&self.symbol);
        if let Err(error) = self.sender.send(StreamCommand {
            symbol: self.instrument.clone(),
            subscribe: false,
        }) {
            warn!(symbol = %self.symbol, %error, "external stream worker stopped before unsubscribe");
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum AlpacaFeed {
    Stocks,
    Crypto,
}

impl AlpacaFeed {
    fn url(self) -> &'static str {
        match self {
            Self::Stocks => ALPACA_STOCK_STREAM,
            Self::Crypto => ALPACA_CRYPTO_STREAM,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Stocks => "stock IEX",
            Self::Crypto => "crypto",
        }
    }

    fn subscription(self, action: &str, symbols: &[String]) -> serde_json::Value {
        match self {
            Self::Stocks => serde_json::json!({
                "action": action,
                "trades": symbols,
                "quotes": symbols,
            }),
            Self::Crypto => serde_json::json!({
                "action": action,
                "trades": symbols,
                "quotes": symbols,
                "orderbooks": symbols,
            }),
        }
    }
}

#[derive(Debug, Deserialize)]
struct AlpacaFrame {
    #[serde(rename = "T")]
    kind: String,
    #[serde(rename = "S")]
    symbol: Option<String>,
    #[serde(rename = "t")]
    timestamp: Option<String>,
    #[serde(rename = "p")]
    price: Option<f64>,
    #[serde(rename = "s")]
    size: Option<f64>,
    #[serde(rename = "i")]
    trade_id: Option<u64>,
    #[serde(rename = "tks")]
    taker_side: Option<String>,
    #[serde(rename = "bp")]
    bid_price: Option<f64>,
    #[serde(rename = "bs")]
    bid_size: Option<f64>,
    #[serde(rename = "ap")]
    ask_price: Option<f64>,
    #[serde(rename = "as")]
    ask_size: Option<f64>,
    #[serde(rename = "b", default)]
    bids: Vec<AlpacaBookLevel>,
    #[serde(rename = "a", default)]
    asks: Vec<AlpacaBookLevel>,
    #[serde(rename = "r")]
    reset: Option<bool>,
    #[serde(rename = "msg")]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AlpacaBookLevel {
    p: f64,
    s: f64,
}

#[derive(Default)]
struct LocalBook {
    initialized: bool,
    bids: HashMap<u64, OrderBookLevel>,
    asks: HashMap<u64, OrderBookLevel>,
}

impl LocalBook {
    fn update(
        &mut self,
        frame: &AlpacaFrame,
    ) -> Option<(Vec<OrderBookLevel>, Vec<OrderBookLevel>)> {
        if frame.reset == Some(true) {
            self.bids.clear();
            self.asks.clear();
            self.initialized = true;
        } else if !self.initialized {
            return None;
        }
        apply_levels(&mut self.bids, &frame.bids);
        apply_levels(&mut self.asks, &frame.asks);
        trim_book_side(&mut self.bids, true);
        trim_book_side(&mut self.asks, false);
        Some((
            sorted_book_side(&self.bids, true),
            sorted_book_side(&self.asks, false),
        ))
    }
}

fn apply_levels(book: &mut HashMap<u64, OrderBookLevel>, updates: &[AlpacaBookLevel]) {
    for level in updates {
        if !level.p.is_finite() || !level.s.is_finite() || level.p <= 0.0 || level.s < 0.0 {
            continue;
        }
        let key = level.p.to_bits();
        if level.s == 0.0 {
            book.remove(&key);
        } else {
            book.insert(
                key,
                OrderBookLevel {
                    price: level.p,
                    quantity: level.s,
                },
            );
        }
    }
}

fn trim_book_side(book: &mut HashMap<u64, OrderBookLevel>, bids: bool) {
    if book.len() <= MAX_BOOK_LEVELS {
        return;
    }
    let mut levels = book.values().copied().collect::<Vec<_>>();
    levels.sort_by(|left, right| {
        let ordering = left.price.total_cmp(&right.price);
        if bids {
            ordering.reverse()
        } else {
            ordering
        }
    });
    levels.truncate(MAX_BOOK_LEVELS);
    book.clear();
    book.extend(
        levels
            .into_iter()
            .map(|level| (level.price.to_bits(), level)),
    );
}

fn sorted_book_side(book: &HashMap<u64, OrderBookLevel>, bids: bool) -> Vec<OrderBookLevel> {
    let mut levels = book.values().copied().collect::<Vec<_>>();
    levels.sort_by(|left, right| {
        let ordering = left.price.total_cmp(&right.price);
        if bids {
            ordering.reverse()
        } else {
            ordering
        }
    });
    levels.truncate(MAX_BOOK_LEVELS);
    levels
}

async fn run_alpaca_stream(
    feed: AlpacaFeed,
    key: String,
    secret: String,
    mut commands: mpsc::UnboundedReceiver<StreamCommand>,
    buses: std::sync::Arc<MarketBusRegistry>,
) {
    let mut active = BTreeSet::new();
    let mut backoff = Duration::from_secs(1);
    loop {
        while active.is_empty() {
            match commands.recv().await {
                Some(command) => {
                    if command.subscribe {
                        active.insert(command.symbol);
                    }
                }
                None => return,
            }
        }

        let mut socket = match tokio_tungstenite::connect_async(feed.url()).await {
            Ok((socket, _)) => socket,
            Err(error) => {
                warn!(feed = feed.name(), %error, "Alpaca live stream connection failed");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        let authentication = serde_json::json!({
            "action": "auth",
            "key": key,
            "secret": secret,
        });
        if let Err(error) = socket
            .send(Message::Text(authentication.to_string().into()))
            .await
        {
            warn!(feed = feed.name(), %error, "Alpaca authentication message could not be sent");
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }

        info!(feed = feed.name(), "Alpaca live stream connected");
        let mut authenticated = false;
        let mut books = HashMap::<String, LocalBook>::new();
        let mut reconnect = false;
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => {
                        let changed = if command.subscribe {
                            active.insert(command.symbol.clone())
                        } else {
                            active.remove(&command.symbol)
                        };
                        if changed && authenticated {
                            let message = feed.subscription(
                                if command.subscribe { "subscribe" } else { "unsubscribe" },
                                &[command.symbol],
                            );
                            if let Err(error) = socket.send(Message::Text(message.to_string().into())).await {
                                warn!(feed = feed.name(), %error, "Alpaca subscription update failed");
                                reconnect = true;
                                break;
                            }
                        }
                    }
                    None => return,
                },
                incoming = socket.next() => match incoming {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<Vec<AlpacaFrame>>(&text) {
                            Ok(frames) => {
                                for frame in frames {
                                    if frame.kind == "success" && frame.message.as_deref() == Some("authenticated") {
                                        authenticated = true;
                                        let symbols = active.iter().cloned().collect::<Vec<_>>();
                                        let message = feed.subscription("subscribe", &symbols);
                                        if let Err(error) = socket.send(Message::Text(message.to_string().into())).await {
                                            warn!(feed = feed.name(), %error, "Alpaca initial subscription failed");
                                            reconnect = true;
                                            break;
                                        }
                                        backoff = Duration::from_secs(1);
                                    } else if frame.kind == "error" {
                                        warn!(feed = feed.name(), message = frame.message.as_deref().unwrap_or("provider error"), "Alpaca stream reported an error");
                                        reconnect = true;
                                        break;
                                    } else if authenticated {
                                        publish_alpaca_frame(feed, frame, &buses, &mut books);
                                    }
                                }
                                if reconnect {
                                    break;
                                }
                            }
                            Err(error) => warn!(feed = feed.name(), %error, "Alpaca stream message could not be decoded"),
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if let Err(error) = socket.send(Message::Pong(payload)).await {
                            warn!(feed = feed.name(), %error, "Alpaca heartbeat response failed");
                            reconnect = true;
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        reconnect = true;
                        break;
                    }
                    Some(Err(error)) => {
                        warn!(feed = feed.name(), %error, "Alpaca live stream read failed");
                        reconnect = true;
                        break;
                    }
                    Some(Ok(_)) => {}
                }
            }
        }
        books.clear();
        if reconnect {
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    }
}

fn publish_alpaca_frame(
    feed: AlpacaFeed,
    frame: AlpacaFrame,
    buses: &MarketBusRegistry,
    books: &mut HashMap<String, LocalBook>,
) {
    let Some(symbol) = frame.symbol.as_deref() else {
        return;
    };
    let symbol = format!("ALPACA:{}", symbol.to_uppercase());
    let Some(timestamp) = frame.timestamp.as_deref().and_then(parse_timestamp_ns) else {
        return;
    };
    let bus = buses.bus(&symbol);
    match frame.kind.as_str() {
        "t" => {
            let (Some(price), Some(quantity)) = (frame.price, frame.size) else {
                return;
            };
            if !price.is_finite() || price <= 0.0 || !quantity.is_finite() || quantity <= 0.0 {
                return;
            }
            let aggressor_side = match frame.taker_side.as_deref() {
                Some("B") => Some(Side::Buy),
                Some("S") => Some(Side::Sell),
                _ => None,
            };
            bus.publish_provider_tick(ProviderTick {
                symbol,
                trade_id: frame.trade_id,
                price,
                quantity,
                aggressor_side,
                timestamp,
            });
        }
        "q" => {
            let (Some(bid_price), Some(bid_size), Some(ask_price), Some(ask_size)) = (
                frame.bid_price,
                frame.bid_size,
                frame.ask_price,
                frame.ask_size,
            ) else {
                return;
            };
            let make_level = |price: f64, quantity: f64| {
                (price.is_finite() && price > 0.0 && quantity.is_finite() && quantity > 0.0)
                    .then_some(OrderBookLevel { price, quantity })
            };
            bus.publish_provider_quote(ProviderQuoteSnapshot {
                symbol,
                timestamp,
                bids: make_level(bid_price, bid_size).into_iter().collect(),
                asks: make_level(ask_price, ask_size).into_iter().collect(),
                kind: ProviderQuoteKind::BestBidAsk,
            });
        }
        "o" if matches!(feed, AlpacaFeed::Crypto) => {
            let book = books.entry(symbol.clone()).or_default();
            let Some((bids, asks)) = book.update(&frame) else {
                return;
            };
            bus.publish_orderbook(OrderBookSnapshot {
                symbol,
                timestamp,
                bids,
                asks,
            });
        }
        _ => {}
    }
}

#[derive(Debug, Deserialize)]
struct OandaPriceFrame {
    #[serde(rename = "type")]
    kind: Option<String>,
    instrument: Option<String>,
    time: Option<String>,
    #[serde(default)]
    bids: Vec<OandaLiquidityLevel>,
    #[serde(default)]
    asks: Vec<OandaLiquidityLevel>,
}

#[derive(Debug, Deserialize)]
struct OandaLiquidityLevel {
    price: String,
    liquidity: String,
}

async fn run_oanda_stream(
    url: String,
    token: String,
    account_id: String,
    mut commands: mpsc::UnboundedReceiver<StreamCommand>,
    buses: std::sync::Arc<MarketBusRegistry>,
) {
    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            warn!(%error, "OANDA stream HTTP client could not be built");
            return;
        }
    };
    let mut active = BTreeSet::new();
    let mut backoff = Duration::from_secs(1);
    loop {
        while active.is_empty() {
            match commands.recv().await {
                Some(command) => {
                    if command.subscribe {
                        active.insert(command.symbol);
                    }
                }
                None => return,
            }
        }
        let instruments = active.iter().cloned().collect::<Vec<_>>().join(",");
        let response = match client
            .get(format!("{url}/accounts/{account_id}/pricing/stream"))
            .bearer_auth(&token)
            .query(&[("instruments", instruments.as_str())])
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                warn!(%error, "OANDA pricing stream request failed");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        if let Err(error) = response.error_for_status_ref() {
            warn!(%error, "OANDA pricing stream returned an HTTP error");
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }
        info!(instruments, "OANDA pricing stream connected");
        let mut chunks = response.bytes_stream();
        let mut pending = Vec::new();
        let mut reconfigure = false;
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => {
                        let changed = if command.subscribe {
                            active.insert(command.symbol)
                        } else {
                            active.remove(&command.symbol)
                        };
                        if changed {
                            reconfigure = true;
                            break;
                        }
                    }
                    None => return,
                },
                chunk = chunks.next() => match chunk {
                    Some(Ok(chunk)) => {
                        pending.extend_from_slice(&chunk);
                        if pending.len() > MAX_OANDA_LINE_BYTES && !pending.contains(&b'\n') {
                            warn!("OANDA stream frame exceeded the 1 MiB line limit");
                            pending.clear();
                            continue;
                        }
                        while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                            let line = pending.drain(..=end).collect::<Vec<_>>();
                            if let Err(error) = publish_oanda_line(&line, &buses) {
                                warn!(%error, "OANDA pricing stream frame was rejected");
                            }
                        }
                    }
                    Some(Err(error)) => {
                        warn!(%error, "OANDA pricing stream read failed");
                        break;
                    }
                    None => break,
                }
            }
        }
        if reconfigure {
            backoff = Duration::from_secs(1);
            continue;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

fn publish_oanda_line(line: &[u8], buses: &MarketBusRegistry) -> Result<(), MarketDataError> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.is_empty() {
        return Ok(());
    }
    let frame: OandaPriceFrame = serde_json::from_slice(line).map_err(|error| {
        MarketDataError::Normalization(format!("OANDA stream JSON was invalid: {error}"))
    })?;
    if frame.kind.as_deref() != Some("PRICE") {
        return Ok(());
    }
    let (Some(instrument), Some(time)) = (frame.instrument, frame.time) else {
        return Err(MarketDataError::Normalization(
            "OANDA price update omitted instrument or time".to_string(),
        ));
    };
    let timestamp = parse_timestamp_ns(&time).ok_or_else(|| {
        MarketDataError::Normalization(format!("OANDA stream returned invalid time `{time}`"))
    })?;
    let bids = parse_oanda_levels(frame.bids, &instrument, true)?;
    let asks = parse_oanda_levels(frame.asks, &instrument, false)?;
    let symbol = format!("OANDA:{}", instrument.to_uppercase());
    buses
        .bus(&symbol)
        .publish_provider_quote(ProviderQuoteSnapshot {
            symbol,
            timestamp,
            bids,
            asks,
            kind: ProviderQuoteKind::LiquidityLadder,
        });
    Ok(())
}

fn parse_oanda_levels(
    levels: Vec<OandaLiquidityLevel>,
    instrument: &str,
    bids: bool,
) -> Result<Vec<OrderBookLevel>, MarketDataError> {
    let mut parsed = levels
        .into_iter()
        .map(|level| {
            let price = level.price.parse::<f64>().map_err(|error| {
                MarketDataError::Normalization(format!(
                    "OANDA returned invalid quote price `{}` for {instrument}: {error}",
                    level.price
                ))
            })?;
            let quantity = level.liquidity.parse::<f64>().map_err(|error| {
                MarketDataError::Normalization(format!(
                    "OANDA returned invalid quote liquidity `{}` for {instrument}: {error}",
                    level.liquidity
                ))
            })?;
            if !price.is_finite() || price <= 0.0 || !quantity.is_finite() || quantity <= 0.0 {
                return Err(MarketDataError::Normalization(format!(
                    "OANDA returned non-positive quote values for {instrument}"
                )));
            }
            Ok(OrderBookLevel { price, quantity })
        })
        .collect::<Result<Vec<_>, _>>()?;
    parsed.sort_by(|left, right| {
        let ordering = left.price.total_cmp(&right.price);
        if bids {
            ordering.reverse()
        } else {
            ordering
        }
    });
    Ok(parsed)
}

fn parse_timestamp_ns(timestamp: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .ok()?
        .timestamp_nanos_opt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_stream_unsubscribes_after_the_last_consumer_closes() {
        let (sender, mut commands) = mpsc::unbounded_channel();
        let manager = ExternalStreamManager {
            alpaca_stocks: Some(sender),
            ..ExternalStreamManager::default()
        };

        let first = manager.subscribe("ALPACA:AAPL").unwrap();
        let command = commands.try_recv().unwrap();
        assert_eq!(command.symbol, "AAPL");
        assert!(command.subscribe);

        let second = manager.subscribe("ALPACA:AAPL").unwrap();
        assert!(commands.try_recv().is_err());
        drop(first);
        assert!(commands.try_recv().is_err());

        drop(second);
        let command = commands.try_recv().unwrap();
        assert_eq!(command.symbol, "AAPL");
        assert!(!command.subscribe);
    }

    #[test]
    fn alpaca_crypto_book_applies_reset_updates_and_removals() {
        let mut book = LocalBook::default();
        let reset = AlpacaFrame {
            kind: "o".to_string(),
            symbol: Some("BTC/USD".to_string()),
            timestamp: None,
            price: None,
            size: None,
            trade_id: None,
            taker_side: None,
            bid_price: None,
            bid_size: None,
            ask_price: None,
            ask_size: None,
            bids: vec![AlpacaBookLevel { p: 100.0, s: 2.0 }],
            asks: vec![AlpacaBookLevel { p: 101.0, s: 3.0 }],
            reset: Some(true),
            message: None,
        };
        assert_eq!(book.update(&reset).unwrap().0.len(), 1);
        let update = AlpacaFrame {
            bids: vec![AlpacaBookLevel { p: 100.0, s: 0.0 }],
            asks: vec![AlpacaBookLevel { p: 102.0, s: 4.0 }],
            reset: Some(false),
            ..reset
        };
        let (bids, asks) = book.update(&update).unwrap();
        assert!(bids.is_empty());
        assert_eq!(asks[0].price, 101.0);
    }

    #[test]
    fn oanda_liquidity_is_a_quote_ladder_not_an_order_book() {
        let buses = MarketBusRegistry::new();
        let mut quotes = buses.bus("OANDA:EUR_USD").subscribe_provider_quotes();
        publish_oanda_line(
            br#"{"type":"PRICE","instrument":"EUR_USD","time":"2026-01-01T00:00:00Z","bids":[{"price":"1.1","liquidity":"100"}],"asks":[{"price":"1.2","liquidity":"200"}]}"#,
            &buses,
        )
        .unwrap();
        let quote = quotes.try_recv().unwrap();
        assert_eq!(quote.kind, ProviderQuoteKind::LiquidityLadder);
        assert_eq!(quote.bids[0].quantity, 100.0);
    }

    #[test]
    fn alpaca_trade_side_remains_unknown_when_provider_omits_it() {
        let buses = MarketBusRegistry::new();
        let mut ticks = buses.bus("ALPACA:AAPL").subscribe_provider_ticks();
        let frame = AlpacaFrame {
            kind: "t".to_string(),
            symbol: Some("AAPL".to_string()),
            timestamp: Some("2026-01-01T00:00:00Z".to_string()),
            price: Some(100.0),
            size: Some(2.0),
            trade_id: Some(1),
            taker_side: None,
            bid_price: None,
            bid_size: None,
            ask_price: None,
            ask_size: None,
            bids: Vec::new(),
            asks: Vec::new(),
            reset: None,
            message: None,
        };
        publish_alpaca_frame(AlpacaFeed::Stocks, frame, &buses, &mut HashMap::new());
        assert_eq!(ticks.try_recv().unwrap().aggressor_side, None);
    }
}
