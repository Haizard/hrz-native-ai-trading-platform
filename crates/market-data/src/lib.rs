//! # `market-data`
//!
//! Ingests, normalizes and persists real-time and historical market data
//! (trades, order book, OHLCV) from exchanges, and republishes it internally.
//!
//! ## Layout
//!
//! | Module | Responsibility |
//! |---|---|
//! | [`exchanges`] | `WireCodec` + `Collector` (one loop, any venue) and `Venue` (REST) |
//! | [`orderbook`] | Maintaining a book from a diff stream, incl. snapshot resync |
//! | [`candle_builder`] | Building OHLCV **from trades** at multiple resolutions |
//! | [`bus`] | In-process pub/sub, one bus per symbol |
//! | [`health`] | Connection health counters + trade-id gap detection |
//! | [`history`] | Recent candles held **in RAM**, never persisted |
//! | [`backfill`] | Historical REST backfill (klines or aggregate trades) |
//! | [`tape`] | Recent trades and the newest book, held **in RAM** |
//!
//! ## Design notes
//!
//! * **Candles come from the trade stream**, not exchange klines, so the
//!   buy/sell volume split is consistent with delta/CVD downstream.
//! * **Nothing is silently dropped.** A trade-id gap or a book sequence gap is
//!   counted and logged; it is the caller's job to resync that window.
//! * **No broker.** Internal fan-out is `tokio::sync::broadcast`; adding Kafka
//!   or NATS is deferred until there's a measured cross-process need.
//!
//! See `docs/04-MARKET-DATA-ENGINE.md`.

#![deny(missing_docs)]

#[cfg(feature = "net")]
pub mod backfill;
pub mod broker;
pub mod bus;
pub mod candle_builder;
pub mod composer;
pub mod concepts;
#[cfg(feature = "net")]
pub mod deribit_options;
#[cfg(feature = "net")]
pub mod deriv;
#[cfg(feature = "net")]
pub mod deriv_trade;
pub mod econ;
pub mod error;
#[cfg(feature = "net")]
pub mod exchanges;
#[cfg(feature = "net")]
pub mod external_candles;
#[cfg(feature = "net")]
pub mod external_streams;
pub mod fred;
#[cfg(feature = "net")]
pub mod health;
pub mod history;
pub mod news;
pub mod orderbook;
#[cfg(feature = "net")]
pub mod scanner;
#[cfg(feature = "net")]
pub mod symbols;
pub mod tape;
#[cfg(feature = "net")]
pub mod window;

#[cfg(feature = "net")]
pub use backfill::{BackfillClient, BackfillSource};
pub use bus::{MarketBusRegistry, MarketEventBus};
pub use candle_builder::{
    CandleBuilder, MultiTimeframeCandleBuilder, LIVE_TIMEFRAMES, STANDARD_TIMEFRAMES,
};
#[cfg(feature = "net")]
pub use deribit_options::{
    currency_for_symbol as deribit_currency_for_symbol, DeribitOptionsClient,
    OPEN_INTEREST_DELAY_SECONDS,
};
pub use error::MarketDataError;
#[cfg(feature = "net")]
pub use exchanges::binance_codec::{BinanceCodec, BINANCE_WS_URL};
#[cfg(feature = "net")]
pub use exchanges::bybit_codec::{
    BybitCodec, BYBIT_BOOK_DEPTH, BYBIT_INVERSE_WS, BYBIT_LINEAR_WS, BYBIT_REST, BYBIT_SPOT_WS,
};
#[cfg(feature = "net")]
pub use exchanges::codec::{Frame, Incoming, Subscription, WireCodec};
#[cfg(feature = "net")]
pub use exchanges::collector::{BookBootstrap, Collector, CollectorConfig, SnapshotFetcher};
#[cfg(feature = "net")]
pub use exchanges::wire;
#[cfg(feature = "net")]
pub use exchanges::ExchangeCollector;
#[cfg(feature = "net")]
pub use external_streams::{ExternalStreamManager, ExternalStreamSubscription};
#[cfg(feature = "net")]
pub use health::{
    spawn_health_publisher, CollectorHealth, HealthStatus, TradeGapDetector,
    HEALTH_PUBLISH_INTERVAL,
};
pub use history::{CandleHistory, HistoryRegistry, DEFAULT_HISTORY_BARS};
pub use orderbook::{DepthDiff, DiffOutcome, OrderBook, OrderBookSynchronizer};
#[cfg(feature = "net")]
pub use symbols::{Instrument, SymbolCheck, SymbolIndex, INDEX_TTL};
pub use tape::{BookCache, LiveRegistry, TradeTape, DEFAULT_TAPE_TRADES};
#[cfg(feature = "net")]
pub use window::{Window, WindowService, WindowSource, MAX_VENUE_BARS};
