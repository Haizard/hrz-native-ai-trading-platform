//! The Concept Registry: every detector as a registered, versioned,
//! self-describing component.
//!
//! One registry, many consumers: the chart's Concept Explorer, the strategy
//! composer, the thesis agent, the math tools, and the skills system all read
//! the same catalog and the same event contract -- so what the chart draws,
//! the strategy trades, and the agent cites can never drift apart.
//!
//! A concept declares three things, and they are deliberately separate:
//!
//! - **The definition** (`name`, `description`): what the concept means.
//! - **The algorithm** (`parameters`, `event_kinds`): how this variant
//!   detects it, versioned (`version`) because two traders define an order
//!   block differently and both are right.
//! - **The interpretation**: left to the consumer -- a strategy trades it,
//!   the thesis cites it, the chart draws it. The registry never prescribes.
//!
//! Every concept also declares the data it honestly needs
//! (`required_channels`), wired to the same `DataChannels` the broker
//! registry uses: a concept that needs aggressor trades is unavailable on a
//! Deriv synthetic by construction, not by a runtime surprise.

use analytics_core::events::{EventKind, MarketEvent};
use analytics_core::types::Side;
use serde::Serialize;

use crate::broker::DataChannels;

/// The library a concept belongs to -- the catalog's top-level grouping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Library {
    /// Smart Money Concepts: structure, liquidity, imbalance.
    Smc,
    /// Supply and demand zones and their lifecycle.
    SupplyDemand,
    /// Volume-derived facts (spikes and friends).
    Volume,
    /// Order-flow facts needing aggressor data.
    OrderFlow,
    /// Candlestick patterns: shape plus local trend context.
    Candles,
    /// Price action: breakouts, retests, structure, ranges.
    PriceAction,
    /// Session concepts: kill zones and session ranges, in UTC.
    Session,
    /// Classical chart patterns: tops, shoulders, triangles, flags.
    Chart,
    /// Harmonic patterns: the platform's calibrated XABCD family.
    Harmonics,
    /// Fibonacci levels of the newest swings.
    Fibonacci,
    /// Technical indicators and their compositions (RSI-PCA and friends).
    Indicators,
    /// Economic events as market catalysts (BLS releases and friends).
    Econ,
    /// Broker-specific price convexity and flow reflexivity measurements.
    MarketStructure,
}

impl Library {
    /// The catalog id prefix, e.g. `smc` for `smc.bos`.
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Smc => "smc",
            Self::SupplyDemand => "sd",
            Self::Volume => "volume",
            Self::OrderFlow => "order_flow",
            Self::Candles => "candles",
            Self::PriceAction => "pa",
            Self::Session => "session",
            Self::Chart => "chart",
            Self::Harmonics => "harmonics",
            Self::Fibonacci => "fib",
            Self::Indicators => "indicators",
            Self::Econ => "econ",
            Self::MarketStructure => "market_structure",
        }
    }
}

/// One tunable parameter of a detector variant.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ConceptParam {
    /// The parameter name (`swing_lookback`).
    pub name: &'static str,
    /// Its default.
    pub default: f64,
    /// The smallest sane value.
    pub min: f64,
    /// The largest sane value.
    pub max: f64,
    /// What it changes, in one clause.
    pub description: &'static str,
}

/// A registered concept: definition, variant, and data declaration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ConceptSpec {
    /// The catalog id, `library.concept` (`smc.bos`).
    pub id: &'static str,
    /// This variant's version (`1.0.0`): a changed detector is a new version.
    pub version: &'static str,
    /// The library it belongs to.
    pub library: Library,
    /// The display name.
    pub name: &'static str,
    /// What the concept means, in one sentence a trader can act on.
    pub description: &'static str,
    /// The variant's tunable parameters.
    pub parameters: &'static [ConceptParam],
    /// The data channels this concept honestly needs (gated per symbol).
    pub required_channels: DataChannels,
    /// Whether this concept renders as an indicator sub-pane below the
    /// chart: the shell fetches its series (GET /indicator-series) and the
    /// engine positions it. Event-only concepts leave this false.
    pub pane: bool,
    /// Whether this concept renders as overlay lines ON the price plot
    /// (EMAs, Bollinger bands): same series fetch, drawn in the price frame.
    pub overlay: bool,
    /// The analytics event kinds this variant emits (the existing detections
    /// it wraps; empty while a concept is declared but not yet detectable).
    pub event_kinds: &'static [EventKind],
}

/// The direction a concept event reads as, from the consumer's chair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// Bullish evidence (a BOS up, a swept sell side).
    Bullish,
    /// Bearish evidence.
    Bearish,
    /// No directional reading (a volume spike).
    Neutral,
}

/// A concept event's lifecycle status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConceptStatus {
    /// Just created, still open to development (a fresh gap).
    Forming,
    /// Confirmed by its own rule (a candle-close break, a sweep close).
    Confirmed,
    /// Its defining condition broke (a retested zone's rule violated).
    Invalidated,
    /// Its lifecycle completed (a filled gap, an aged-out zone).
    Expired,
}

/// The standardized event contract -- the one shape every consumer reads.
///
/// Carries levels, never prose: `price_level` and the zone band are numbers
/// a chart draws and an agent cites verbatim. `evidence` holds the
/// kind-specific measured facts (the swept touches, the spike multiple).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConceptEvent {
    /// The emitting concept's catalog id.
    pub concept_id: String,
    /// The emitting variant's version.
    pub concept_version: String,
    /// The market the bar closed on.
    pub symbol: String,
    /// The resolution that produced the bar.
    pub timeframe: String,
    /// The consumer-side direction.
    pub direction: Direction,
    /// The lifecycle status.
    pub status: ConceptStatus,
    /// Open time of the bar that caused the event, unix nanoseconds.
    pub event_time_ns: i64,
    /// The level the event is about, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_level: Option<f64>,
    /// The bottom of a band, for band-shaped concepts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone_low: Option<f64>,
    /// The top of a band, for band-shaped concepts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone_high: Option<f64>,
    /// The measured facts, kind-specific (never prose).
    pub evidence: serde_json::Value,
    /// The bar range the determination used: (start_ns, end_ns).
    pub bars: (i64, i64),
}

// ---------------------------------------------------------------------------
// The first catalog: the existing detections, registered as concepts.

/// Shared lookback tuning (the engine's own `structure_lookback`).
///
/// The default must be the engine's default: a declared 10 replayed at 3 is a
/// catalog that lies about what the chart drew (the audit measured it).
const STRUCTURE_PARAMS: &[ConceptParam] = &[ConceptParam {
    name: "swing_lookback",
    default: 3.0,
    min: 3.0,
    max: 60.0,
    description: "bars either side a swing must clear to count",
}];

/// The fair-value gap's own knob: how much of the middle bar's range the gap
/// must clear before it counts as displacement rather than a hairline.
const FVG_PARAMS: &[ConceptParam] = &[ConceptParam {
    name: "fvg_min_fraction",
    default: 0.125,
    min: 0.01,
    max: 1.0,
    description: "the gap's size as a fraction of the middle bar's range",
}];

/// The standard oscillator window, exposed so a trader can use their own
/// definition of "short term" without changing the registered detector.
const PERIOD_PARAM: &[ConceptParam] = &[ConceptParam {
    name: "period",
    default: 14.0,
    min: 2.0,
    max: 200.0,
    description: "bars in the measurement window",
}];

const LONG_PERIOD_PARAM: &[ConceptParam] = &[ConceptParam {
    name: "period",
    default: 20.0,
    min: 2.0,
    max: 200.0,
    description: "bars in the measurement window",
}];

const MACD_PARAMS: &[ConceptParam] = &[
    ConceptParam {
        name: "fast_period",
        default: 12.0,
        min: 2.0,
        max: 100.0,
        description: "fast EMA period",
    },
    ConceptParam {
        name: "slow_period",
        default: 26.0,
        min: 3.0,
        max: 200.0,
        description: "slow EMA period; must exceed fast_period",
    },
    ConceptParam {
        name: "signal_period",
        default: 9.0,
        min: 2.0,
        max: 100.0,
        description: "signal smoothing period",
    },
];

const BOLLINGER_PARAMS: &[ConceptParam] = &[
    ConceptParam {
        name: "period",
        default: 20.0,
        min: 2.0,
        max: 200.0,
        description: "moving average window",
    },
    ConceptParam {
        name: "deviations",
        default: 2.0,
        min: 0.25,
        max: 5.0,
        description: "standard deviation band width",
    },
];

const STACK_PARAMS: &[ConceptParam] = &[
    ConceptParam {
        name: "fast_period",
        default: 20.0,
        min: 2.0,
        max: 100.0,
        description: "fast moving average period",
    },
    ConceptParam {
        name: "medium_period",
        default: 50.0,
        min: 3.0,
        max: 200.0,
        description: "medium moving average period",
    },
    ConceptParam {
        name: "slow_period",
        default: 200.0,
        min: 4.0,
        max: 500.0,
        description: "slow moving average period",
    },
];

/// The volume spike tuning.
const SPIKE_PARAMS: &[ConceptParam] = &[ConceptParam {
    name: "spike_multiple",
    default: 2.5,
    min: 1.2,
    max: 20.0,
    description: "multiple of the recent average that counts as a spike",
}];

const CONVEXITY_PARAMS: &[ConceptParam] = &[ConceptParam {
    name: "lookback_period",
    default: 20.0,
    min: 5.0,
    max: 100.0,
    description: "bars used to normalize price impact or quote-path curvature",
}];

/// The registry itself: every concept the platform knows, newest-last within
/// a library so the id order reads as the catalog was built.
#[must_use]
pub fn concept_registry() -> &'static [ConceptSpec] {
    &[
        ConceptSpec {
            id: "pa.flipping_markets",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Flipping Markets 2.0",
            description: "Multi-timeframe supply/demand zones, inefficiency, structure breaks and retest setups from the Flipping Markets Trading Plan.",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[],
        },
        ConceptSpec {
            id: "pa.apa",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "APA Trading Physiology",
            description: "Liquidity areas, consumption, market shifts, timeframe cycles, trouble areas and confirmed APA entries.",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[],
        },
        ConceptSpec {
            id: "pa.alchemist_msnr",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Alchemist MSNR",
            description: "Body levels, freshness, flips, swing structure, Fibonacci and multi-timeframe sweep and retest setups.",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[],
        },
        ConceptSpec {
            id: "smc.bos",
            version: "1.0.0",
            library: Library::Smc,
            name: "Break of Structure",
            description: "a close through the last swing in the trend's direction -- continuation with a level to cite",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Bos],
        },
        ConceptSpec {
            id: "smc.choch",
            version: "1.0.0",
            library: Library::Smc,
            name: "Change of Character",
            description: "a close through the last swing against the trend's direction -- the first structure-level reversal evidence",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Choch],
        },
        ConceptSpec {
            id: "smc.liquidity_sweep",
            version: "1.0.0",
            library: Library::Smc,
            name: "Liquidity Sweep",
            description: "price ran beyond a liquidity level and closed back inside it -- the pool was taken without acceptance",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::LiquiditySweep],
        },
        ConceptSpec {
            id: "smc.fvg",
            version: "1.0.0",
            library: Library::Smc,
            name: "Fair Value Gap",
            description: "an imbalance left by displacement, tracked from creation to fill -- the zone price may return to",
            parameters: FVG_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::FvgCreated, EventKind::FvgFilled],
        },
        ConceptSpec {
            id: "smc.ifvg",
            version: "1.0.0",
            library: Library::Smc,
            name: "Inverse Fair Value Gap",
            description: "a gap whose close-through failed it flips polarity -- the zone now works against its birth",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::FvgInvalidated],
        },
        ConceptSpec {
            id: "smc.bpr",
            version: "1.0.0",
            library: Library::Smc,
            name: "Balanced Price Range",
            description: "two opposite open gaps overlapping -- the overlap is the balance price gravitates back to",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::BprCreated],
        },
        ConceptSpec {
            id: "smc.order_block",
            version: "1.0.0",
            library: Library::Smc,
            name: "Order Block",
            description: "the last opposing candle before a displacement-driven break -- where the move was loaded, and where it may return",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::OrderBlockCreated, EventKind::OrderBlockMitigated],
        },
        ConceptSpec {
            id: "smc.breaker_block",
            version: "1.0.0",
            library: Library::Smc,
            name: "Breaker Block",
            description: "an order block whose close-through failed it flips type -- the failed support becomes the resistance",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::OrderBlockInvalidated],
        },
        ConceptSpec {
            id: "smc.premium_discount",
            version: "1.0.0",
            library: Library::Smc,
            name: "Premium / Discount",
            description: "the dealing range split at its 50% equilibrium -- longs hunt in discount, shorts in premium",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::PremiumDiscount],
        },
        ConceptSpec {
            id: "smc.equal_levels",
            version: "1.0.0",
            library: Library::Smc,
            name: "Equal Highs / Equal Lows",
            description: "two same-side swings within a hair of each other -- the stops resting there are the pool price comes for",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::EqualLevels],
        },
        ConceptSpec {
            id: "smc.rejection_block",
            version: "1.0.0",
            library: Library::Smc,
            name: "Rejection Block",
            description: "a long-wick candle where the wick IS the zone -- the rejection lives in the part that got refused",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[
                EventKind::RejectionBlockCreated,
                EventKind::RejectionBlockMitigated,
            ],
        },
        ConceptSpec {
            id: "smc.mitigation_block",
            version: "1.0.0",
            library: Library::Smc,
            name: "Mitigation Block",
            description: "the failed-auction block: liquidity swept without a structure break -- institutions mitigated, price reverses",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[
                EventKind::MitigationBlockCreated,
                EventKind::MitigationBlockMitigated,
                EventKind::MitigationBlockInvalidated,
            ],
        },
        ConceptSpec {
            id: "smc.liquidity_grab",
            version: "1.0.0",
            library: Library::Smc,
            name: "Liquidity Grab",
            description: "a sweep whose own bar closes with conviction the other way -- the pool was taken and the turn is already moving",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::LiquidityGrab],
        },
        ConceptSpec {
            id: "smc.inducement",
            version: "1.0.0",
            library: Library::Smc,
            name: "Inducement",
            description: "the nearest opposing liquidity in the trend's direction -- the trap set before the real move continues",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Inducement],
        },
        ConceptSpec {
            id: "smc.turtle_soup",
            version: "1.0.0",
            library: Library::Smc,
            name: "Turtle Soup",
            description: "a break of a significant swing that re-enters the range within bars -- the false breakout Linda Raschke named",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::TurtleSoup],
        },
        ConceptSpec {
            id: "smc.displacement",
            version: "1.0.0",
            library: Library::Smc,
            name: "Displacement",
            description: "ICT's energetic candle: a body at least twice the 14-bar average, closing at a fresh 20-bar extreme",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Displacement],
        },
        ConceptSpec {
            id: "smc.internal_range_liquidity",
            version: "1.0.0",
            library: Library::Smc,
            name: "Internal Range Liquidity",
            description: "minor-swing pools resting INSIDE the dealing range -- the draw the internal move hunts first",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::InternalRangeLiquidity],
        },
        ConceptSpec {
            id: "smc.external_range_liquidity",
            version: "1.0.0",
            library: Library::Smc,
            name: "External Range Liquidity",
            description: "the dealing range's own extremes -- the pools the whole move is drawn on",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ExternalRangeLiquidity],
        },
        ConceptSpec {
            id: "smc.judas_swing",
            version: "1.0.0",
            library: Library::Smc,
            name: "Judas Swing",
            description: "the session-open false move: a trade beyond the Asian range inside a kill zone's first hour that closes back in",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::JudasSwing],
        },
        ConceptSpec {
            id: "econ.nfp",
            version: "1.0.0",
            library: Library::Econ,
            name: "Non-Farm Payrolls",
            description: "the Employment Situation's headline against expectation -- the surprise in sigmas, the macro bias in words, the market's own reaction as confirmation",
            parameters: &[],
            required_channels: DataChannels::MACRO,
            pane: false,
            overlay: false,
            event_kinds: &[],
        },
        ConceptSpec {
            id: "econ.cpi",
            version: "1.0.0",
            library: Library::Econ,
            name: "CPI Release",
            description: "the inflation print against expectation -- the surprise, the bias, and the rule that the market's reaction is the confirmation, never the headline",
            parameters: &[],
            required_channels: DataChannels::MACRO,
            pane: false,
            overlay: false,
            event_kinds: &[],
        },
        ConceptSpec {
            id: "econ.fomc",
            version: "1.0.0",
            library: Library::Econ,
            name: "FOMC Decision",
            description: "the funds target's own change, from the Fed's data -- the decision IS the surprise, the rate's direction is the bias",
            parameters: &[],
            required_channels: DataChannels::MACRO,
            pane: false,
            overlay: false,
            event_kinds: &[],
        },
        ConceptSpec {
            id: "econ.claims",
            version: "1.0.0",
            library: Library::Econ,
            name: "Initial Jobless Claims",
            description: "the weekly labor pulse against its trailing mean -- higher-frequency than NFP, lower drama, same surprise discipline",
            parameters: &[],
            required_channels: DataChannels::MACRO,
            pane: false,
            overlay: false,
            event_kinds: &[],
        },
        ConceptSpec {
            id: "econ.pce",
            version: "1.0.0",
            library: Library::Econ,
            name: "PCE Inflation",
            description: "the Fed's preferred inflation gauge as its YoY change against expectation -- hotter is hawkish, and the reaction still confirms",
            parameters: &[],
            required_channels: DataChannels::MACRO,
            pane: false,
            overlay: false,
            event_kinds: &[],
        },
        ConceptSpec {
            id: "econ.gdp",
            version: "1.0.0",
            library: Library::Econ,
            name: "GDP Release",
            description: "real GDP's annualized quarterly change against its trailing mean -- the growth read, in the same surprise discipline",
            parameters: &[],
            required_channels: DataChannels::MACRO,
            pane: false,
            overlay: false,
            event_kinds: &[],
        },
        ConceptSpec {
            id: "smc.power_of_three",
            version: "1.0.0",
            library: Library::Smc,
            name: "Power of Three",
            description: "accumulation, manipulation, distribution: the Asian range, the Judas sweep, and the displaced expansion through the far side",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::PowerOfThree],
        },
        ConceptSpec {
            id: "smc.silver_bullet",
            version: "1.0.0",
            library: Library::Smc,
            name: "Silver Bullet",
            description: "ICT's timed model: a liquidity sweep inside the 07:00, 14:00, or 18:00 UTC window, then the displaced FVG in the reversal's direction",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::SilverBullet],
        },
        ConceptSpec {
            id: "smc.unicorn",
            version: "1.0.0",
            library: Library::Smc,
            name: "Unicorn Model",
            description: "the fusion zone: a breaker and an FVG at the same prices, and price entering the overlap",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::UnicornModel],
        },
        ConceptSpec {
            id: "smc.model2022",
            version: "1.0.0",
            library: Library::Smc,
            name: "2022 Mentorship Model",
            description: "yesterday's extreme swept today, then the character change against the sweep -- the daily model ICT taught in 2022",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Model2022],
        },
        ConceptSpec {
            id: "smc.market_maker_model",
            version: "1.0.0",
            library: Library::Smc,
            name: "Market Maker Model",
            description: "the full curve: the Asian accumulation, the Judas manipulation, and the distribution reaching the OPPOSITE external pool -- the model completes at the pool, not before",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::MarketMakerModel],
        },
        ConceptSpec {
            id: "smc.mss",
            version: "1.0.0",
            library: Library::Smc,
            name: "Market Structure Shift",
            description: "a close through the newest swing AGAINST the prevailing trend -- the distinct shift, not the continuation BOS already names",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Mss],
        },
        ConceptSpec {
            id: "smc.equilibrium",
            version: "1.0.0",
            library: Library::Smc,
            name: "Equilibrium",
            description: "the dealing range's own 50% line as its own level -- the border premium and discount are measured against",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Equilibrium],
        },
        ConceptSpec {
            id: "smc.consequent_encroachment",
            version: "1.0.0",
            library: Library::Smc,
            name: "Consequent Encroachment",
            description: "the newest fair value gap's 50% midpoint -- ICT's own name for the level price owes a respect",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ConsequentEncroachment],
        },
        ConceptSpec {
            id: "smc.liquidity_void_fill",
            version: "1.0.0",
            library: Library::Smc,
            name: "Liquidity Void Fill",
            description: "a fair value gap traded fully back through -- the void's own lifecycle, completed from open to filled",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::LiquidityVoidFill],
        },
        ConceptSpec {
            id: "smc.trendline_sweep",
            version: "1.0.0",
            library: Library::Smc,
            name: "Trendline Liquidity Sweep",
            description: "a trade through the validated trendline that closes back behind it -- the line's own liquidity, taken and returned",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::TrendlineSweep],
        },
        ConceptSpec {
            id: "smc.mtf_alignment",
            version: "1.0.0",
            library: Library::Smc,
            name: "Multi-Timeframe Alignment",
            description: "the chart's structure and the 4x-higher timeframe's structure agreeing -- fired when the agreement starts, never while it merely persists",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::MtfAlignment],
        },
        ConceptSpec {
            id: "smc.mtf_zone_alignment",
            version: "1.0.0",
            library: Library::Smc,
            name: "MTF Zone Alignment",
            description: "the same price zone present on two timeframes at once -- the level both scales defend",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::MtfZoneAlignment],
        },
        ConceptSpec {
            id: "session.london_killzone",
            version: "1.0.0",
            library: Library::Session,
            name: "London Kill Zone",
            description: "07:00-10:00 UTC (ICT's London window) -- the range the session formed, drawn as its own box",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::LondonKillZone],
        },
        ConceptSpec {
            id: "session.new_york_killzone",
            version: "1.0.0",
            library: Library::Session,
            name: "New York Kill Zone",
            description: "12:00-15:00 UTC (ICT's New York window) -- the range the session formed, drawn as its own box",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::NewYorkKillZone],
        },
        ConceptSpec {
            id: "session.previous_day_levels",
            version: "1.0.0",
            library: Library::Session,
            name: "Previous Day High/Low",
            description: "the day that just closed, as a range from its first bar -- the level every intraday plan starts from",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::PreviousDayLevels],
        },
        ConceptSpec {
            id: "session.previous_week_levels",
            version: "1.0.0",
            library: Library::Session,
            name: "Previous Week High/Low",
            description: "the week that just closed, as a range from its first bar -- the swing trader's frame",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::PreviousWeekLevels],
        },
        ConceptSpec {
            id: "session.previous_month_levels",
            version: "1.0.0",
            library: Library::Session,
            name: "Previous Month High/Low",
            description: "the month that just closed, as a range from its first bar -- the position trader's frame",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::PreviousMonthLevels],
        },
        ConceptSpec {
            id: "session.monthly_open",
            version: "1.0.0",
            library: Library::Session,
            name: "Monthly Open",
            description: "the new month's opening price, once, at its first bar -- the level the month is measured against (UTC)",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::MonthlyOpen],
        },
        ConceptSpec {
            id: "session.daily_bias",
            version: "1.0.0",
            library: Library::Session,
            name: "Daily Bias",
            description: "the new day opening outside the closed day's range with the structure agreeing -- the day's lean, once, at the roll",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::DailyBias],
        },
        ConceptSpec {
            id: "session.htf_candle_bias",
            version: "1.0.0",
            library: Library::Session,
            name: "HTF Candle Bias",
            description: "the newest completed higher-timeframe bar's own direction with the structure lean agreeing -- the higher timeframe's candle vote",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HtfCandleBias],
        },
        ConceptSpec {
            id: "session.opening_gap",
            version: "1.0.0",
            library: Library::Session,
            name: "Opening Gap",
            description: "today's open against yesterday's close, sized -- the overnight repricing, measured not assumed",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::OpeningGap],
        },
        ConceptSpec {
            id: "session.opening_range_breakout",
            version: "1.0.0",
            library: Library::Session,
            name: "Opening Range Breakout",
            description: "the UTC day's first-hour range broken, in the break's direction -- the asian range's rule generalized to the chart's own session",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::OpeningRangeBreakout],
        },
        ConceptSpec {
            id: "session.weekly_bias",
            version: "1.0.0",
            library: Library::Session,
            name: "Weekly Bias",
            description: "the new week opening outside the closed week's range with the structure agreeing -- the week's lean, once, at the roll",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::WeeklyBias],
        },
        ConceptSpec {
            id: "session.asian_range",
            version: "1.0.0",
            library: Library::Session,
            name: "Asian Range",
            description: "00:00-07:00 UTC -- the band the Asian session built, which London and New York trade against",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::AsianRange],
        },
        ConceptSpec {
            id: "session.daily_open",
            version: "1.0.0",
            library: Library::Session,
            name: "Daily Open",
            description: "the day's opening price -- the level the day is judged against",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::DailyOpen],
        },
        ConceptSpec {
            id: "session.weekly_open",
            version: "1.0.0",
            library: Library::Session,
            name: "Weekly Open",
            description: "the week's opening price (UTC Monday) -- the level the week is judged against",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::WeeklyOpen],
        },
        ConceptSpec {
            id: "smc.smt_divergence",
            version: "1.0.0",
            library: Library::Smc,
            name: "SMT Divergence",
            description: "the crack in correlation: one market sweeps a swing its pair does not confirm (a PAIR concept, scanned via /concept-events/smt)",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[],
        },
        ConceptSpec {
            id: "chart.double_top_bottom",
            version: "1.0.0",
            library: Library::Chart,
            name: "Double Top / Double Bottom",
            description: "two swings at one level with a real dip between, confirmed through the neckline -- the market said the level twice",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::DoubleTopBottom],
        },
        ConceptSpec {
            id: "chart.head_shoulders",
            version: "1.0.0",
            library: Library::Chart,
            name: "Head & Shoulders",
            description: "three swings with the middle highest and the shoulders symmetric, confirmed through the neckline -- the classic distribution top (and its inverse)",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HeadShoulders],
        },
        ConceptSpec {
            id: "chart.triangle",
            version: "1.0.0",
            library: Library::Chart,
            name: "Triangle",
            description: "converging structure: flat tops with rising lows (ascending), the mirror (descending), or both sides closing in (symmetrical)",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Triangle],
        },
        ConceptSpec {
            id: "chart.flag",
            version: "1.0.0",
            library: Library::Chart,
            name: "Flag",
            description: "a strong impulse then a tight counter channel -- the trend catching its breath before the next leg",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Flag],
        },
        ConceptSpec {
            id: "chart.wedge",
            version: "1.0.0",
            library: Library::Chart,
            name: "Wedge",
            description: "both swing lines sloping the same way while converging -- rising wedges break down, falling wedges break up",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Wedge],
        },
        ConceptSpec {
            id: "chart.triple_top_bottom",
            version: "1.0.0",
            library: Library::Chart,
            name: "Triple Top / Triple Bottom",
            description: "three swings at one level with the neckline broken -- the market said it a third time, and meant it",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::TripleTopBottom],
        },
        ConceptSpec {
            id: "chart.rectangle",
            version: "1.0.0",
            library: Library::Chart,
            name: "Rectangle Breakout",
            description: "flat tops and flat bottoms as the channel, and the side that finally gave way",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::RectangleBreakout],
        },
        ConceptSpec {
            id: "chart.cup_and_handle",
            version: "1.0.0",
            library: Library::Chart,
            name: "Cup and Handle",
            description: "a rounded bottom back to its rim, a shallow handle in the upper half, and the resumption",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::CupAndHandle],
        },
        ConceptSpec {
            id: "chart.pennant",
            version: "1.0.0",
            library: Library::Chart,
            name: "Pennant",
            description: "a strong impulse with a converging small channel -- the flag's tighter cousin",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Pennant],
        },
        ConceptSpec {
            id: "chart.trend_channel",
            version: "1.0.0",
            library: Library::Chart,
            name: "Trend Channel",
            description: "the validated trendline and its parallel counterpart -- price inside the two is the channel, a close beyond either is the signal",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::TrendChannel],
        },
        ConceptSpec {
            id: "chart.diamond",
            version: "1.0.0",
            library: Library::Chart,
            name: "Diamond",
            description: "broadening immediately followed by contracting, at the range's edge -- the market expanding its mind then changing it",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Diamond],
        },
        ConceptSpec {
            id: "chart.inverse_cup_handle",
            version: "1.0.0",
            library: Library::Chart,
            name: "Inverse Cup and Handle",
            description: "the rounded top with its shallow handle in the lower half, confirmed on the break through the rim",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::InverseCupHandle],
        },
        ConceptSpec {
            id: "chart.rounding_bottom_top",
            version: "1.0.0",
            library: Library::Chart,
            name: "Rounding Bottom / Top",
            description: "the arc without the handle -- the gradual turn recovering to the rim and closing straight through it",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::RoundingBottomTop],
        },
        ConceptSpec {
            id: "chart.broadening",
            version: "1.0.0",
            library: Library::Chart,
            name: "Broadening Formation",
            description: "the megaphone: three ascending highs against three descending lows, the range expanding on both sides, directional on the break",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::BroadeningFormation],
        },
        ConceptSpec {
            id: "chart.trendline",
            version: "1.0.0",
            library: Library::Chart,
            name: "Trendline",
            description: "the swing-anchored line through two lows (or highs), validated by its third touch, broken by the newest close",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::TrendlineBreak],
        },
        ConceptSpec {
            id: "harmonics.gartley",
            version: "1.0.0",
            library: Library::Harmonics,
            name: "Gartley",
            description: "the classic XABCD: B at the 0.618 retracement, D completing at the 0.786 -- the harmonic the family is named for",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HarmonicGartley],
        },
        ConceptSpec {
            id: "harmonics.bat",
            version: "1.0.0",
            library: Library::Harmonics,
            name: "Bat",
            description: "the deep XABCD: B shallow, D completing at the 0.886 of XA -- the pattern that taught the family patience",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HarmonicBat],
        },
        ConceptSpec {
            id: "harmonics.butterfly",
            version: "1.0.0",
            library: Library::Harmonics,
            name: "Butterfly",
            description: "the extended XABCD: D completing BEYOND X at the 1.272 extension -- the pattern that ends past the start",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HarmonicButterfly],
        },
        ConceptSpec {
            id: "harmonics.crab",
            version: "1.0.0",
            library: Library::Harmonics,
            name: "Crab",
            description: "the deepest completion: D at the 1.618 extension of XA -- exhaustion, not continuation",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HarmonicCrab],
        },
        ConceptSpec {
            id: "harmonics.shark",
            version: "1.0.0",
            library: Library::Harmonics,
            name: "Shark",
            description: "the newer harmonic: C beyond A, D at the 0.886-1.13 of the extended range",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HarmonicShark],
        },
        ConceptSpec {
            id: "harmonics.cypher",
            version: "1.0.0",
            library: Library::Harmonics,
            name: "Cypher",
            description: "the pattern with the B inside XA and the C beyond it: D completing at the 0.786 of XC",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HarmonicCypher],
        },
        ConceptSpec {
            id: "harmonics.abcd",
            version: "1.0.0",
            library: Library::Harmonics,
            name: "AB=CD",
            description: "the measured move: the CD leg mirrors the AB leg in price and time -- symmetry as the signal",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HarmonicAbcd],
        },
        ConceptSpec {
            id: "harmonics.three_drives",
            version: "1.0.0",
            library: Library::Harmonics,
            name: "Three Drives",
            description: "three pushes at Fibonacci extensions (1.272-1.618): the trend exhausting itself in threes",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HarmonicThreeDrives],
        },
        ConceptSpec {
            id: "harmonics.wolfe_wave",
            version: "1.0.0",
            library: Library::Harmonics,
            name: "Wolfe Wave",
            description: "the five-point wave with the channel rules and the 1-4 target line -- the pattern whose own geometry names the exit",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::WolfeWave],
        },
        ConceptSpec {
            id: "fib.retracement",
            version: "1.0.0",
            library: Library::Fibonacci,
            name: "Fibonacci Retracement",
            description: "the newest swing's retracement ladder (23.6 through 78.6) -- the levels, from the swing's own prices",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::FibRetracement],
        },
        ConceptSpec {
            id: "fib.golden_pocket",
            version: "1.0.0",
            library: Library::Fibonacci,
            name: "Golden Pocket",
            description: "the 0.618-0.65 band of the newest swing -- the pocket traders actually mean",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::GoldenPocket],
        },
        ConceptSpec {
            id: "fib.extension",
            version: "1.0.0",
            library: Library::Fibonacci,
            name: "Fibonacci Extension",
            description: "the 1.272 and 1.618 levels beyond the newest swing -- where the leg projects",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::FibExtension],
        },
        ConceptSpec {
            id: "fib.confluence",
            version: "1.0.0",
            library: Library::Fibonacci,
            name: "Fibonacci Confluence",
            description: "two swings' levels agreeing within tolerance -- the band where the math agrees with itself",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::FibConfluence],
        },
        ConceptSpec {
            id: "fib.time_zones",
            version: "1.0.0",
            library: Library::Fibonacci,
            name: "Fibonacci Time Zones",
            description: "the swing's Fibonacci-count bars (3, 5, 8, 13, 21, 34, 55) -- time measured from the origin",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::FibTimeZone],
        },
        ConceptSpec {
            id: "fib.ote",
            version: "1.0.0",
            library: Library::Fibonacci,
            name: "Optimal Trade Entry",
            description: "ICT's entry band: the 0.62-0.79 retracement of the newest swing -- wider than the golden pocket, and the entry's own name",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::OptimalTradeEntry],
        },
        ConceptSpec {
            id: "indicators.rsi_pca",
            version: "1.0.0",
            library: Library::Indicators,
            name: "RSI-PCA Model",
            description: "the neurotrader model, in-house: RSI at 2..24, principal components of the family, a least-squares read of the next 6 bars, walk-forward with no leak -- the prediction's quantile extremes are the signal",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::RsiPcaSignal],
        },
        ConceptSpec {
            id: "indicators.rsi",
            version: "1.0.0",
            library: Library::Indicators,
            name: "RSI",
            description: "Wilder's relative strength index over 14 bars -- the momentum measurement itself, in its own pane with the 30/70 bands",
            parameters: PERIOD_PARAM,
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::RsiZoneCross],
        },
        ConceptSpec {
            id: "indicators.rsi_divergence",
            version: "1.0.0",
            library: Library::Indicators,
            name: "RSI Divergence",
            description: "the RSI line plus every confirmed RSI/price divergence in view -- the oscillator and its disagreement with price, one pane",
            parameters: PERIOD_PARAM,
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::RsiDivergenceSignal],
        },
        ConceptSpec {
            id: "indicators.rsi_family",
            version: "1.0.0",
            library: Library::Indicators,
            name: "RSI Family",
            description: "every RSI period 2..24 as one ribbon -- clustered lines are a consensus trend, a fanning ribbon is a transition; the information the PCA model quantifies, visible",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::RsiFamilyConsensus],
        },
        ConceptSpec {
            id: "indicators.stochastic",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Stochastic",
            description: "Lane's %K/%D over 14 and 3 -- where the close sits inside its own recent range, with the 80/20 bands",
            parameters: &[
                ConceptParam {
                    name: "period",
                    default: 14.0,
                    min: 2.0,
                    max: 200.0,
                    description: "%K lookback window",
                },
                ConceptParam {
                    name: "smooth",
                    default: 3.0,
                    min: 1.0,
                    max: 50.0,
                    description: "%D smoothing window",
                },
            ],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::StochasticZoneEntry, EventKind::StochasticCross],
        },
        ConceptSpec {
            id: "indicators.cci",
            version: "1.0.0",
            library: Library::Indicators,
            name: "CCI",
            description: "Lambert's commodity channel index over 20 -- the typical price's distance from its own mean, in mean deviations",
            parameters: LONG_PERIOD_PARAM,
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::CciZoneEntry],
        },
        ConceptSpec {
            id: "indicators.williams_r",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Williams %R",
            description: "the stochastic's mirror on -100..0 -- how far the close sits from the window's high",
            parameters: PERIOD_PARAM,
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::WilliamsZoneEntry],
        },
        ConceptSpec {
            id: "indicators.roc",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Rate of Change",
            description: "the 12-bar rate of change -- momentum as a plain percentage around the zero line",
            parameters: &[ConceptParam {
                name: "period",
                default: 12.0,
                min: 1.0,
                max: 200.0,
                description: "bars used to measure price change",
            }],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::RocZeroCross],
        },
        ConceptSpec {
            id: "indicators.obv",
            version: "1.0.0",
            library: Library::Indicators,
            name: "On-Balance Volume",
            description: "Granville's running signed-volume total -- whether volume confirms the price's own extremes",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::ObvDivergence],
        },
        ConceptSpec {
            id: "indicators.adx",
            version: "1.0.0",
            library: Library::Indicators,
            name: "ADX",
            description: "Wilder's average directional index with +DI/-DI -- whether a trend exists at all, and which side owns it",
            parameters: PERIOD_PARAM,
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::AdxTrendCross],
        },
        ConceptSpec {
            id: "indicators.bollinger_percent",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Bollinger %B + Bandwidth",
            description: "where the close sits inside the bands, beside the bands' own width -- the squeeze made visible",
            parameters: BOLLINGER_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::BollingerSqueeze],
        },
        ConceptSpec {
            id: "indicators.keltner",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Keltner Channels",
            description: "the 20-EMA with two-ATR bands -- volatility as a channel around the trend's own average",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[EventKind::KeltnerBreakout],
        },
        ConceptSpec {
            id: "indicators.donchian",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Donchian Channels",
            description: "the 20-bar highest high and lowest low -- the turtle traders' channel",
            parameters: LONG_PERIOD_PARAM,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[EventKind::DonchianBreakout],
        },
        ConceptSpec {
            id: "indicators.supertrend",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Supertrend",
            description: "the ATR ratchet stop that never retreats -- its flips are the trend's own statement",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[EventKind::SupertrendFlip],
        },
        ConceptSpec {
            id: "indicators.psar",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Parabolic SAR",
            description: "Wilder's accelerating stop-and-reverse -- the stop that speeds up as the trend proves itself",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[EventKind::PsarFlip],
        },
        ConceptSpec {
            id: "indicators.ichimoku",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Ichimoku Cloud",
            description: "Hosoda's five lines with the kumo as a fill -- the cloud's own side colors it, price out of it is the breakout",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[
                EventKind::IchimokuTenkanKijunCross,
                EventKind::IchimokuKijunCross,
                EventKind::IchimokuCloudBreakout,
                EventKind::IchimokuKumoTwist,
            ],
        },
        ConceptSpec {
            id: "indicators.tsi",
            version: "1.0.0",
            library: Library::Indicators,
            name: "True Strength Index",
            description: "Blau's double-smoothed momentum with its signal line -- bounded, so the cross means something",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::TsiCross],
        },
        ConceptSpec {
            id: "indicators.awesome",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Awesome Oscillator",
            description: "Williams's 5/34 midpoint difference as a zero-anchored histogram",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::AwesomeZeroCross],
        },
        ConceptSpec {
            id: "indicators.ad_line",
            version: "1.0.0",
            library: Library::Indicators,
            name: "A/D Line",
            description: "cumulative money-flow volume -- where the close lands inside its own bar, accumulated",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::AdDivergence],
        },
        ConceptSpec {
            id: "indicators.cmf",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Chaikin Money Flow",
            description: "the 20-bar money-flow ratio around zero -- accumulation versus distribution, normalized",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::CmfZeroCross],
        },
        ConceptSpec {
            id: "indicators.mfi",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Money Flow Index",
            description: "the RSI's own ratio computed on money flow -- the RSI with volume's vote",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::MfiZoneEntry],
        },
        ConceptSpec {
            id: "indicators.anchored_vwap",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Anchored VWAP",
            description: "volume-weighted price from the newest swing high and swing low -- the anchors traders actually use",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[EventKind::AvwapCross],
        },
        ConceptSpec {
            id: "indicators.chandelier",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Chandelier Exit",
            description: "the stop hanging three ATR off the 22-bar extremes -- Le Beau's trailing exit",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[EventKind::ChandelierFlip],
        },
        ConceptSpec {
            id: "indicators.hv",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Historical Volatility",
            description: "the 20-bar return deviation with its own percentile rank -- the volatility regime, quantified",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::HvRegimeShift],
        },
        ConceptSpec {
            id: "indicators.zscore",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Z-Score",
            description: "how many sigmas from its own mean price currently is -- the mean-reversion measurement itself",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::ZscoreZoneEntry],
        },
        ConceptSpec {
            id: "indicators.kalman",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Kalman Filter",
            description: "the local-level Kalman estimate of price -- the adaptive trend line, smoother than any fixed average",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[EventKind::KalmanCross],
        },
        ConceptSpec {
            id: "indicators.changepoint",
            version: "1.0.0",
            library: Library::Indicators,
            name: "CUSUM Change-Point",
            description: "the cumulative deviation of returns normalized by their own sigma -- the regime break, statistically pinned",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::ChangePoint],
        },
        ConceptSpec {
            id: "indicators.entropy",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Shannon Entropy",
            description: "the return distribution's disorder, normalized 0..1 -- order versus disorder as a measurement",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::EntropyRegimeShift],
        },
        ConceptSpec {
            id: "indicators.bayesian_drift",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Bayesian Drift",
            description: "the posterior mean of the drift with its 95% band -- the trend AND its uncertainty, which is the whole Bayesian point",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::BayesianDriftShift],
        },
        ConceptSpec {
            id: "indicators.ar_forecast",
            version: "1.0.0",
            library: Library::Indicators,
            name: "AR(2) Forecast",
            description: "the two-lag autoregression's one-step forecast of the next return, refit every bar",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::ArForecastCross],
        },
        ConceptSpec {
            id: "indicators.garch",
            version: "1.0.0",
            library: Library::Indicators,
            name: "GARCH(1,1)",
            description: "volatility that remembers: the canonical recursion with omega from the window's own variance",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::GarchRegimeShift],
        },
        ConceptSpec {
            id: "indicators.hmm",
            version: "1.0.0",
            library: Library::Indicators,
            name: "HMM Regime",
            description: "a two-state Gaussian hidden Markov model, EM-fit on the window -- the volatile state's posterior, 0 to 1",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::HmmRegimeShift],
        },
        ConceptSpec {
            id: "indicators.pairs",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Pairs (Cointegration)",
            description: "the Engle-Granger spread's z-score with the mean-reversion gate in the label -- a pair that does not mean-revert is two prices, and it says so",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[],
        },
        ConceptSpec {
            id: "indicators.macd_family",
            version: "1.0.0",
            library: Library::Indicators,
            name: "MACD Family",
            description: "the MACD line of every fast period 2..24 (slow = 2x fast) as one ribbon on the zero line -- the family's agreement is the trend's, visible",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::MacdFamilyConsensus],
        },
        ConceptSpec {
            id: "indicators.atr_family",
            version: "1.0.0",
            library: Library::Indicators,
            name: "ATR Family",
            description: "every ATR period 2..24 as one ribbon -- volatility agreeing across periods is a real regime, one period spiking alone is noise",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::AtrFamilyExpansion],
        },
        ConceptSpec {
            id: "indicators.ema_family",
            version: "1.0.0",
            library: Library::Indicators,
            name: "EMA Ribbon (GMMA)",
            description: "the Guppy ribbon on the price plot: short EMAs 3..15 and long EMAs 30..60 in two tones -- the groups separating and joining is the trend's life cycle",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[EventKind::GmmaCross],
        },
        ConceptSpec {
            id: "indicators.macd",
            version: "1.0.0",
            library: Library::Indicators,
            name: "MACD",
            description: "the 12/26 EMA difference, its 9-bar signal, and the histogram between them -- momentum as two lines and bars in one pane",
            parameters: MACD_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[
                EventKind::MacdSignalCross,
                EventKind::MacdZeroCross,
                EventKind::MacdDivergenceSignal,
            ],
        },
        ConceptSpec {
            id: "indicators.atr",
            version: "1.0.0",
            library: Library::Indicators,
            name: "ATR",
            description: "Wilder's average true range over 14 bars -- the volatility measurement itself, one line in its own pane",
            parameters: PERIOD_PARAM,
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[EventKind::AtrExpansion],
        },
        ConceptSpec {
            id: "indicators.ema",
            version: "1.0.0",
            library: Library::Indicators,
            name: "EMA Stack",
            description: "the 20/50/200 exponential averages on the price plot -- the trend stack traders actually watch",
            parameters: STACK_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[EventKind::EmaCross],
        },
        ConceptSpec {
            id: "indicators.sma",
            version: "1.0.0",
            library: Library::Indicators,
            name: "SMA Stack",
            description: "the 20/50/200 simple averages on the price plot -- the slower read of the same trend",
            parameters: STACK_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[EventKind::SmaCross],
        },
        ConceptSpec {
            id: "indicators.bollinger",
            version: "1.0.0",
            library: Library::Indicators,
            name: "Bollinger Bands",
            description: "the 20-bar average with its two-sigma bands on the price plot -- volatility as a channel around price",
            parameters: BOLLINGER_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: true,
            event_kinds: &[EventKind::BollingerBreakout, EventKind::BollingerReversion],
        },
        ConceptSpec {
            id: "sd.zone_tested",
            version: "1.0.0",
            library: Library::SupplyDemand,
            name: "Supply/Demand Zone Test",
            description: "price traded into a fresh supply or demand zone -- the zone's first test is its strongest",
            parameters: STRUCTURE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ZoneTested],
        },
        ConceptSpec {
            id: "sd.zone_compression",
            version: "1.0.0",
            library: Library::SupplyDemand,
            name: "Zone Compression",
            description: "a zone thinner than half an ATR -- the range squeezed flat, and the flatness is the information",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ZoneCompression],
        },
        ConceptSpec {
            id: "sd.proximal_distal",
            version: "1.0.0",
            library: Library::SupplyDemand,
            name: "Proximal / Distal Lines",
            description: "the zone's own entry and stop lines: the edge nearest price and the edge that invalidates it",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ProximalDistal],
        },
        ConceptSpec {
            id: "sd.zone_strength",
            version: "1.0.0",
            library: Library::SupplyDemand,
            name: "Zone Strength Score",
            description: "touches, recency, and departure strength in one 0-100 score -- the zone's own resume, in the event's magnitude",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ZoneStrength],
        },
        ConceptSpec {
            id: "volume.spike",
            version: "1.0.0",
            library: Library::Volume,
            name: "Volume Spike",
            description: "bar volume at a multiple of the recent average -- participation arrived",
            parameters: SPIKE_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::VolumeSpike],
        },
        ConceptSpec {
            id: "volume.initial_balance",
            version: "1.0.0",
            library: Library::Volume,
            name: "Initial Balance",
            description: "the session's first-hour range -- the breakout through it and the reversal that closes back inside",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[
                EventKind::InitialBalanceBreakout,
                EventKind::InitialBalanceReversal,
            ],
        },
        ConceptSpec {
            id: "volume.single_prints",
            version: "1.0.0",
            library: Library::Volume,
            name: "Single Prints",
            description: "price cells the market traded exactly once -- unfinished auction levels it owes a revisit",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::SinglePrint],
        },
        ConceptSpec {
            id: "volume.acceptance",
            version: "1.0.0",
            library: Library::Volume,
            name: "Acceptance Beyond Value",
            description: "two consecutive closes beyond the value area's edge -- one close is a probe, two is acceptance",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::AcceptanceEvent],
        },
        ConceptSpec {
            id: "volume.poor_extreme",
            version: "1.0.0",
            library: Library::Volume,
            name: "Poor High / Low",
            description: "a swing extreme whose own cell carries heavy time -- the auction never rejected it, unfinished business at the edge",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::PoorExtreme],
        },
        ConceptSpec {
            id: "volume.poc",
            version: "1.0.0",
            library: Library::Volume,
            name: "Point of Control",
            description: "the heaviest volume bucket -- the price the market accepted most (empty on zero-volume instruments, honestly)",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::VolumePoc],
        },
        ConceptSpec {
            id: "volume.value_area",
            version: "1.0.0",
            library: Library::Volume,
            name: "Value Area",
            description: "the band where the bulk of the volume traded (VAH to VAL) -- acceptance lives inside, rejection outside",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ValueArea],
        },
        ConceptSpec {
            id: "volume.hvn",
            version: "1.0.0",
            library: Library::Volume,
            name: "High-Volume Nodes",
            description: "accepted price: the histogram's local maxima, banded -- where the market was content to trade",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HighVolumeNode],
        },
        ConceptSpec {
            id: "volume.lvn",
            version: "1.0.0",
            library: Library::Volume,
            name: "Low-Volume Nodes",
            description: "rejected price: the histogram's local minima, banded -- the gaps price moves through fast",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::LowVolumeNode],
        },
        ConceptSpec {
            id: "order_flow.delta_shift",
            version: "1.0.0",
            library: Library::OrderFlow,
            name: "Delta Shift",
            description: "bar delta at a multiple of its recent average absolute value -- aggressors leaned one way",
            parameters: SPIKE_PARAMS,
            required_channels: DataChannels::TRADES_AGGRESSOR,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::DeltaShift],
        },
        ConceptSpec {
            id: "candles.crt",
            version: "1.0.0",
            library: Library::Candles,
            name: "Candle Range Theory (CRT)",
            description: "a closed candle sweeps one side of the prior candle's high-low range and reclaims it; the untouched extreme is the projected target",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[
                EventKind::CrtBullish,
                EventKind::CrtBearish,
                EventKind::CrtDistribution,
            ],
        },
        ConceptSpec {
            id: "candles.hammer",
            version: "1.0.0",
            library: Library::Candles,
            name: "Hammer",
            description: "a long lower wick with a small top body at a local low -- rejection of lower prices after a down move",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Hammer],
        },
        ConceptSpec {
            id: "candles.hanging_man",
            version: "1.0.0",
            library: Library::Candles,
            name: "Hanging Man",
            description: "the hammer shape at a local high -- the same candle, and the trend is the only thing that tells them apart",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HangingMan],
        },
        ConceptSpec {
            id: "candles.shooting_star",
            version: "1.0.0",
            library: Library::Candles,
            name: "Shooting Star",
            description: "a long upper wick with a small bottom body at a local high -- rejection of higher prices after an up move",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ShootingStar],
        },
        ConceptSpec {
            id: "candles.inverted_hammer",
            version: "1.0.0",
            library: Library::Candles,
            name: "Inverted Hammer",
            description: "the shooting-star shape at a local low -- buyers tested higher after a down move",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::InvertedHammer],
        },
        ConceptSpec {
            id: "candles.doji",
            version: "1.0.0",
            library: Library::Candles,
            name: "Doji",
            description: "open and close nearly equal -- the bar could not decide",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Doji],
        },
        ConceptSpec {
            id: "candles.marubozu",
            version: "1.0.0",
            library: Library::Candles,
            name: "Marubozu",
            description: "a full-body bar with no wicks worth naming -- one side owned the whole bar",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Marubozu],
        },
        ConceptSpec {
            id: "candles.engulfing",
            version: "1.0.0",
            library: Library::Candles,
            name: "Engulfing",
            description: "this bar's body covers the previous bar's body entirely -- a one-bar takeover",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Engulfing],
        },
        ConceptSpec {
            id: "candles.harami",
            version: "1.0.0",
            library: Library::Candles,
            name: "Harami",
            description: "a small bar inside the previous bar's body -- the move paused, and pauses reverse or resolve",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Harami],
        },
        ConceptSpec {
            id: "candles.morning_star",
            version: "1.0.0",
            library: Library::Candles,
            name: "Morning Star",
            description: "down bar, small indecision bar, up bar back past the first's midpoint -- a three-bar bottoming sequence",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::MorningStar],
        },
        ConceptSpec {
            id: "candles.evening_star",
            version: "1.0.0",
            library: Library::Candles,
            name: "Evening Star",
            description: "up bar, small indecision bar, down bar back past the first's midpoint -- a three-bar topping sequence",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::EveningStar],
        },
        ConceptSpec {
            id: "candles.piercing_line",
            version: "1.0.0",
            library: Library::Candles,
            name: "Piercing Line",
            description: "a down bar, then an up bar opening lower and closing past its midpoint -- buyers reclaimed half the drop in one bar",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::PiercingLine],
        },
        ConceptSpec {
            id: "candles.dark_cloud_cover",
            version: "1.0.0",
            library: Library::Candles,
            name: "Dark Cloud Cover",
            description: "an up bar, then a down bar opening higher and closing past its midpoint -- sellers took back half the rally",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::DarkCloudCover],
        },
        ConceptSpec {
            id: "candles.three_white_soldiers",
            version: "1.0.0",
            library: Library::Candles,
            name: "Three White Soldiers",
            description: "three consecutive strong up bars closing near their highs -- sustained initiative buying",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ThreeWhiteSoldiers],
        },
        ConceptSpec {
            id: "candles.three_black_crows",
            version: "1.0.0",
            library: Library::Candles,
            name: "Three Black Crows",
            description: "three consecutive strong down bars closing near their lows -- sustained initiative selling",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ThreeBlackCrows],
        },
        ConceptSpec {
            id: "candles.dragonfly_doji",
            version: "1.0.0",
            library: Library::Candles,
            name: "Dragonfly Doji",
            description: "the doji with the long lower shadow and the close at the top -- the sellers were answered",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::DragonflyDoji],
        },
        ConceptSpec {
            id: "candles.gravestone_doji",
            version: "1.0.0",
            library: Library::Candles,
            name: "Gravestone Doji",
            description: "the doji with the long upper shadow and the close at the bottom -- the buyers were answered",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::GravestoneDoji],
        },
        ConceptSpec {
            id: "candles.long_legged_doji",
            version: "1.0.0",
            library: Library::Candles,
            name: "Long-Legged Doji",
            description: "indecision stretched both ways -- the bar that means the next one decides",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::LongLeggedDoji],
        },
        ConceptSpec {
            id: "candles.spinning_top",
            version: "1.0.0",
            library: Library::Candles,
            name: "Spinning Top",
            description: "small body with shadows both sides -- the move caught its breath",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::SpinningTop],
        },
        ConceptSpec {
            id: "candles.tweezer",
            version: "1.0.0",
            library: Library::Candles,
            name: "Tweezer Tops / Bottoms",
            description: "two bars printing the same extreme -- the level was tested twice and held or broke",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Tweezer],
        },
        ConceptSpec {
            id: "candles.kicker",
            version: "1.0.0",
            library: Library::Candles,
            name: "Kicker",
            description: "a gap against the prior bar's direction with a full body through it -- the market changed its mind overnight",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Kicker],
        },
        ConceptSpec {
            id: "candles.matching_low",
            version: "1.0.0",
            library: Library::Candles,
            name: "Matching Low",
            description: "two closes at the same low -- the level absorbed the second try",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::MatchingLow],
        },
        ConceptSpec {
            id: "candles.on_neck",
            version: "1.0.0",
            library: Library::Candles,
            name: "On-Neck",
            description: "the down bar's close met by an up bar closing just above it -- pressure, not reversal yet",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::OnNeck],
        },
        ConceptSpec {
            id: "candles.three_inside",
            version: "1.0.0",
            library: Library::Candles,
            name: "Three Inside Up / Down",
            description: "a harami confirmed by the third bar closing through -- the pause resolves",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ThreeInside],
        },
        ConceptSpec {
            id: "candles.three_outside",
            version: "1.0.0",
            library: Library::Candles,
            name: "Three Outside Up / Down",
            description: "an engulfing confirmed by the third bar continuing -- the takeover holds",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ThreeOutside],
        },
        ConceptSpec {
            id: "candles.three_methods",
            version: "1.0.0",
            library: Library::Candles,
            name: "Rising / Falling Three Methods",
            description: "small counter-bars inside the first bar's body, then the trend resumes -- the textbook continuation",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::ThreeMethods],
        },
        ConceptSpec {
            id: "candles.abandoned_baby",
            version: "1.0.0",
            library: Library::Candles,
            name: "Abandoned Baby",
            description: "a doji gapped away from both neighbors -- the island top or bottom",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::AbandonedBaby],
        },
        ConceptSpec {
            id: "candles.tri_star",
            version: "1.0.0",
            library: Library::Candles,
            name: "Tri-Star",
            description: "three consecutive dojis -- total indecision at the extreme",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::TriStar],
        },
        ConceptSpec {
            id: "candles.stick_sandwich",
            version: "1.0.0",
            library: Library::Candles,
            name: "Stick Sandwich",
            description: "two same-close bars with an opposite bar between -- the market keeps re-testing one price",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::StickSandwich],
        },
        ConceptSpec {
            id: "candles.mat_hold",
            version: "1.0.0",
            library: Library::Candles,
            name: "Mat Hold",
            description: "the gap that never fills while small bars try -- strength the pullbacks cannot touch",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::MatHold],
        },
        ConceptSpec {
            id: "candles.tasuki_gap",
            version: "1.0.0",
            library: Library::Candles,
            name: "Tasuki Gap",
            description: "the gap window after a strong bar, tested but not closed",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::TasukiGap],
        },
        ConceptSpec {
            id: "candles.upside_gap_two_crows",
            version: "1.0.0",
            library: Library::Candles,
            name: "Upside Gap Two Crows",
            description: "a bearish engulfing of the gapped bar while the gap above the first bar survives -- the gap lives, the momentum dies",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::UpsideGapTwoCrows],
        },
        ConceptSpec {
            id: "candles.ladder_bottom",
            version: "1.0.0",
            library: Library::Candles,
            name: "Ladder Bottom",
            description: "consecutive down bars then a gap up -- the decline lost its stairs",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::LadderBottom],
        },
        ConceptSpec {
            id: "candles.belt_hold",
            version: "1.0.0",
            library: Library::Candles,
            name: "Belt-Hold",
            description: "a long body opening at the extreme and closing near the other -- one side owned the whole bar",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::BeltHold],
        },
        ConceptSpec {
            id: "candles.hikkake",
            version: "1.0.0",
            library: Library::Candles,
            name: "Hikkake",
            description: "the inside-bar trap: a false break one way that springs the other",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Hikkake],
        },
        ConceptSpec {
            id: "pa.breakout",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Breakout",
            description: "a close beyond the recent 20-bar extreme -- the range gave way, in the close's direction",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Breakout],
        },
        ConceptSpec {
            id: "pa.failed_breakout",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Failed Breakout",
            description: "closed beyond the extreme, then closed back inside -- the break was rejected, and the other side owns it now",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::FailedBreakout],
        },
        ConceptSpec {
            id: "pa.retest",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Breakout Retest",
            description: "broke out, came back to the level, and held it -- the broken boundary works as its new role",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::Retest],
        },
        ConceptSpec {
            id: "pa.higher_highs",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Higher Highs / Lower Lows",
            description: "the newest swing highs AND lows stepping the same way -- the trend's structure, confirmed by both sides of it",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::HigherHighs],
        },
        ConceptSpec {
            id: "pa.range_contraction",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Range Contraction",
            description: "the tightest ten-bar span of its recent peers -- compression, the state expansion is born from",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::RangeContraction],
        },
        ConceptSpec {
            id: "pa.round_numbers",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Round Numbers",
            description: "a close crossing the psychological grid (half the power of ten below price) -- the level the whole market watches, in the cross's direction",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::RoundNumberCross],
        },
        ConceptSpec {
            id: "pa.level_rejection",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Level Rejection",
            description: "a wick into a support/resistance zone that closes away -- the rejection event the zone alone never named",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::LevelRejection],
        },
        ConceptSpec {
            id: "pa.level_flip",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Support/Resistance Flip",
            description: "the level traded through, then held as the opposite side on the retest -- support become resistance, or the mirror",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::LevelFlip],
        },
        ConceptSpec {
            id: "pa.compression_breakout",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Compression Breakout",
            description: "the fused signal: a contracted range broken WITH a displacement body -- the squeeze and the energy, one event",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::CompressionBreakout],
        },
        ConceptSpec {
            id: "pa.volume_confirmed_breakout",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Volume-Confirmed Breakout",
            description: "a close beyond the 20-bar extreme with at least 1.5x the trailing average volume -- the breakout with the crowd behind it",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::VolumeConfirmedBreakout],
        },
        ConceptSpec {
            id: "pa.regime",
            version: "1.0.0",
            library: Library::PriceAction,
            name: "Trend/Range Regime",
            description: "the ADX says whether a trend exists, the DIs say who owns it, and the structure must agree -- the event is the SHIFT, never the state",
            parameters: &[],
            required_channels: DataChannels::CANDLES,
            pane: false,
            overlay: false,
            event_kinds: &[EventKind::RegimeShift],
        },
        ConceptSpec {
            id: "market_structure.broker_convexity",
            version: "1.0.0",
            library: Library::MarketStructure,
            name: "Broker-Aware Convexity",
            description: "selects a price-path or flow-reflexivity model from the broker data actually available; never presents a proxy as options GEX",
            parameters: CONVEXITY_PARAMS,
            required_channels: DataChannels::CANDLES,
            pane: true,
            overlay: false,
            event_kinds: &[],
        },
    ]
}

/// One concept by id.
#[must_use]
pub fn concept(id: &str) -> Option<&'static ConceptSpec> {
    concept_registry().iter().find(|c| c.id == id)
}

/// Immutable archived detector definitions. When a concept receives a new
/// version, move its previous `ConceptSpec` here without changing its fields;
/// version-pinned strategies continue to resolve that exact definition.
///
/// The registry has not retired any versions yet, so this starts empty. Each
/// archived entry remains executable through its declared event kinds and the
/// versioned dispatcher used by `DetectionPlan`.
pub const ARCHIVED_CONCEPT_VERSIONS: &[ConceptSpec] = &[];

/// Resolve a detector by canonical id and exact version, whether current or
/// archived. Never substitutes the current version for a missing pin.
#[must_use]
pub fn concept_version(id: &str, version: &str) -> Option<&'static ConceptSpec> {
    let spec = concept_registry()
        .iter()
        .chain(ARCHIVED_CONCEPT_VERSIONS.iter())
        .find(|spec| spec.id == id && spec.version == version)?;
    if !spec.event_kinds.is_empty() && !analytics_core::events::supports_event_version(version) {
        return None;
    }
    if (spec.pane || spec.overlay)
        && !analytics_core::indicator_series::supports_indicator_series_version(version)
    {
        return None;
    }
    Some(spec)
}

/// The concepts available on one symbol, by the channel rule: a concept is
/// available exactly when the symbol's product serves every channel the
/// concept requires. Bare symbols parse as binance:spot.
#[must_use]
pub fn available_for(symbol: &str) -> Vec<&'static ConceptSpec> {
    let parsed = crate::broker::VenueSymbol::parse(symbol);
    // Unknown venues get the honest floor: candles only, nothing claimed.
    let channels = parsed.channels().unwrap_or(DataChannels::CANDLES);
    concept_registry()
        .iter()
        .filter(|c| channels.supports(c.required_channels))
        .collect()
}

/// Wrap one analytics event in the contract. Returns None when no registered
/// concept emits that kind (every kind in the engine's list is wrapped, so a
/// None means the catalog drifted from the engine -- the test below pins it).
#[must_use]
pub fn as_concept_event(event: &MarketEvent) -> Option<ConceptEvent> {
    let concept = concept_registry()
        .iter()
        .find(|c| c.event_kinds.contains(&event.kind))?;
    as_concept_event_for(event, concept)
}

/// One registry event as a line an agent can cite verbatim.
///
/// Levels, never prose: a thesis that says "bullish BOS at 108,250" is
/// grounded because the number came from the detector, not from the model.
/// Every consumer of concept evidence -- `/agent/ask`, the chat socket, and
/// the deterministic auto-thesis -- uses this formatter so the same event
/// reads the same everywhere.
#[must_use]
pub fn concept_event_line(event: &ConceptEvent) -> String {
    let dir = match event.direction {
        Direction::Bullish => "bullish",
        Direction::Bearish => "bearish",
        Direction::Neutral => "neutral",
    };
    let level = event
        .price_level
        .map(|p| format!(" at {p}"))
        .unwrap_or_default();
    let zone = match (event.zone_low, event.zone_high) {
        (Some(lo), Some(hi)) => format!(" (zone {lo}..{hi})"),
        _ => String::new(),
    };
    format!(
        "[{} v{}] {} {}{} {} -- {}",
        event.concept_id,
        event.concept_version,
        dir,
        event.concept_id.split('.').nth(1).unwrap_or(&event.concept_id),
        level,
        zone,
        match event.status {
            ConceptStatus::Forming => "forming",
            ConceptStatus::Confirmed => "confirmed",
            ConceptStatus::Invalidated => "invalidated",
            ConceptStatus::Expired => "expired",
        }
    )
}

/// Registry events as citable evidence lines, newest first and capped.
///
/// `events` is expected oldest-first (the watcher lane's order); the reverse
/// puts the freshest detections ahead of the stale ones, which is the order a
/// thesis should read them in.
#[must_use]
pub fn concept_evidence_lines<'a>(
    events: impl IntoIterator<Item = &'a MarketEvent>,
    limit: usize,
) -> Vec<String> {
    let mut mapped: Vec<ConceptEvent> = events
        .into_iter()
        .filter_map(as_concept_event)
        .collect();
    mapped.reverse();
    mapped
        .into_iter()
        .take(limit)
        .map(|event| concept_event_line(&event))
        .collect()
}

/// Wrap an event using an explicitly resolved concept version.
#[must_use]
pub fn as_concept_event_for(
    event: &MarketEvent,
    concept: &'static ConceptSpec,
) -> Option<ConceptEvent> {
    if !concept.event_kinds.contains(&event.kind) {
        return None;
    }
    let direction = match event.side {
        // A break carries the direction of the close; a sweep carries the
        // liquidity's side, and taken sell-side liquidity is bullish evidence.
        Some(Side::Buy) if event.kind == EventKind::LiquiditySweep => Direction::Bearish,
        Some(Side::Sell) if event.kind == EventKind::LiquiditySweep => Direction::Bullish,
        Some(Side::Buy) => Direction::Bullish,
        Some(Side::Sell) => Direction::Bearish,
        None => Direction::Neutral,
    };
    let status = match event.kind {
        EventKind::FvgCreated | EventKind::BprCreated => ConceptStatus::Forming,
        EventKind::FvgFilled
        | EventKind::OrderBlockMitigated
        | EventKind::RejectionBlockMitigated
        | EventKind::MitigationBlockMitigated => ConceptStatus::Expired,
        EventKind::FvgInvalidated => ConceptStatus::Invalidated,
        _ => ConceptStatus::Confirmed,
    };
    let mut evidence = serde_json::Map::new();
    evidence.insert("close".to_string(), serde_json::json!(event.close));
    evidence.insert(
        "event_kind".to_string(),
        serde_json::json!(event.kind.name()),
    );
    if let Some(magnitude) = event.magnitude {
        evidence.insert("magnitude".to_string(), serde_json::json!(magnitude));
    }
    // The detector's own vertices and rig travel with the event, so the
    // renderer draws the path the rule saw rather than a second guess at it.
    if let Some(geometry) = &event.geometry {
        if !geometry.points.is_empty() {
            evidence.insert("points".to_string(), serde_json::json!(geometry.points));
        }
        if !geometry.rungs.is_empty() {
            evidence.insert("rungs".to_string(), serde_json::json!(geometry.rungs));
        }
        if let Some(anchors) = geometry.anchors {
            evidence.insert(
                "anchors".to_string(),
                serde_json::json!([anchors.0, anchors.1, anchors.2, anchors.3]),
            );
        }
    }
    Some(ConceptEvent {
        concept_id: concept.id.to_string(),
        concept_version: concept.version.to_string(),
        symbol: event.symbol.clone(),
        timeframe: event.timeframe.to_string(),
        direction,
        status,
        event_time_ns: event.bar_time,
        price_level: Some(event.price),
        zone_low: event.zone_low,
        zone_high: event.zone_high,
        evidence: serde_json::Value::Object(evidence),
        bars: (event.formed_at.unwrap_or(event.bar_time), event.bar_time),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evidence_lines_carry_the_detector_version_and_its_levels() {
        let event = MarketEvent {
            kind: EventKind::FvgCreated,
            symbol: "BTCUSDT".into(),
            timeframe: analytics_core::types::Timeframe::M5,
            bar_time: 1_700_000_000_000_000_000,
            close: 106.0,
            price: 101.0,
            side: Some(Side::Buy),
            zone_low: Some(100.0),
            zone_high: Some(102.0),
            magnitude: None,
            geometry: None,
            formed_at: None,
        };
        let line = concept_event_line(&as_concept_event(&event).expect("a registered concept"));
        assert!(line.starts_with("[smc.fvg v"), "got {line}");
        assert!(line.contains("bullish"), "got {line}");
        assert!(line.contains("at 101"), "got {line}");
        assert!(line.contains("zone 100..102"), "got {line}");
        assert!(line.contains("forming"), "got {line}");

        let lines = concept_evidence_lines([event].iter(), 12);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0], line);
    }

    #[test]
    fn the_registry_is_integrity_checked() {
        let registry = concept_registry();
        assert!(registry.len() >= 7, "the first catalog is seeded");
        let mut ids: Vec<&str> = registry.iter().map(|c| c.id).collect();
        ids.sort_unstable();
        let unique = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), unique, "ids are unique");
        for c in registry {
            assert!(
                c.id.starts_with(c.library.prefix()),
                "{} under its library",
                c.id
            );
            assert!(c.version.split('.').count() == 3, "{} semver", c.id);
            // Every declared kind is wrap-able: the catalog must not drift
            // from the engine it consumes.
            for kind in c.event_kinds {
                assert!(EventKind::ALL.contains(kind), "{kind:?} is an engine kind");
            }
        }
    }

    #[test]
    fn channel_gating_keeps_order_flow_off_synthetics() {
        let deriv = available_for("DERIV:VOLATILITY 10");
        assert!(
            deriv.iter().any(|c| c.id == "smc.bos"),
            "candle concepts run on synthetics"
        );
        assert!(
            !deriv.iter().any(|c| c.id == "order_flow.delta_shift"),
            "delta needs aggressor trades a synthetic does not have"
        );
        let spot = available_for("BTCUSDT");
        assert!(spot.iter().any(|c| c.id == "order_flow.delta_shift"));
    }

    #[test]
    fn the_contract_wraps_a_bos_with_levels_and_evidence() {
        let event = MarketEvent {
            kind: EventKind::Bos,
            symbol: "BTCUSDT".to_string(),
            timeframe: analytics_core::types::Timeframe::M15,
            bar_time: 1_700_000_000_000_000_000,
            close: 108_260.0,
            price: 108_250.0,
            side: Some(Side::Buy),
            zone_low: None,
            zone_high: None,
            magnitude: None,
            geometry: None,
            formed_at: Some(1_699_999_000_000_000_000),
        };
        let wrapped = as_concept_event(&event).expect("a bos wraps");
        assert_eq!(wrapped.concept_id, "smc.bos");
        assert_eq!(wrapped.concept_version, "1.0.0");
        assert_eq!(wrapped.direction, Direction::Bullish);
        assert_eq!(wrapped.status, ConceptStatus::Confirmed);
        assert_eq!(wrapped.price_level, Some(108_250.0));
        assert_eq!(wrapped.bars.0, 1_699_999_000_000_000_000);
        let json = serde_json::to_string(&wrapped).expect("serializes");
        assert!(json.contains("\"concept_id\":\"smc.bos\""));
        assert!(json.contains("\"direction\":\"bullish\""));

        // A sell-side sweep reads bullish (the liquidity's side was taken).
        let sweep = MarketEvent {
            kind: EventKind::LiquiditySweep,
            side: Some(Side::Sell),
            zone_low: Some(100.0),
            zone_high: Some(101.0),
            ..event.clone()
        };
        let wrapped = as_concept_event(&sweep).expect("a sweep wraps");
        assert_eq!(wrapped.concept_id, "smc.liquidity_sweep");
        assert_eq!(wrapped.direction, Direction::Bullish);
        assert_eq!(wrapped.zone_low, Some(100.0));

        // An FVG is Forming at creation and Expired at fill.
        let fvg = MarketEvent {
            kind: EventKind::FvgCreated,
            ..event
        };
        assert_eq!(
            as_concept_event(&fvg).expect("wraps").status,
            ConceptStatus::Forming
        );
        let fvg = MarketEvent {
            kind: EventKind::FvgFilled,
            ..fvg
        };
        assert_eq!(
            as_concept_event(&fvg).expect("wraps").status,
            ConceptStatus::Expired
        );
    }
    #[test]
    fn indicator_signals_map_to_their_concepts() {
        use analytics_core::events::{EventKind, MarketEvent};
        use analytics_core::types::{Side, Timeframe};
        let mk = |kind: EventKind| MarketEvent {
            kind,
            symbol: "T".into(),
            timeframe: Timeframe::H1,
            bar_time: 1,
            close: 100.0,
            price: 100.0,
            side: Some(Side::Buy),
            zone_low: Some(99.0),
            zone_high: Some(101.0),
            magnitude: None,
            geometry: None,
            formed_at: None,
        };
        for (kind, want) in [
            (EventKind::RsiZoneCross, "indicators.rsi"),
            (EventKind::RsiFamilyConsensus, "indicators.rsi_family"),
            (EventKind::RsiDivergenceSignal, "indicators.rsi_divergence"),
            (EventKind::MacdSignalCross, "indicators.macd"),
            (EventKind::MacdZeroCross, "indicators.macd"),
            (EventKind::EmaCross, "indicators.ema"),
            (EventKind::SmaCross, "indicators.sma"),
            (EventKind::BollingerBreakout, "indicators.bollinger"),
            (EventKind::AtrExpansion, "indicators.atr"),
        ] {
            let mapped = crate::concepts::as_concept_event(&mk(kind));
            assert!(mapped.is_some(), "{want} maps its signal");
            assert_eq!(mapped.expect("mapped").concept_id, want);
        }
    }

    #[test]
    fn a_detectors_vertices_ride_the_wire_as_evidence() {
        use analytics_core::events::{EventGeometry, EventKind, MarketEvent};
        use analytics_core::types::{Side, Timeframe};
        let ev = |kind: EventKind, geometry: EventGeometry| MarketEvent {
            kind,
            symbol: "T".into(),
            timeframe: Timeframe::H1,
            bar_time: 3,
            close: 100.0,
            price: 100.0,
            side: Some(Side::Sell),
            zone_low: Some(99.0),
            zone_high: Some(101.0),
            magnitude: None,
            geometry: Some(geometry),
            formed_at: Some(1),
        };
        // A chart pattern's pivots travel as points: the router draws the shape
        // the detector found, not one reconstructed from a level and two bars.
        let wrapped = as_concept_event(&ev(
            EventKind::DoubleTopBottom,
            EventGeometry::path(vec![(1, 101.0), (2, 99.0), (3, 101.0)]),
        ))
        .expect("a double top wraps");
        assert_eq!(
            wrapped.evidence["points"],
            serde_json::json!([[1, 101.0], [2, 99.0], [3, 101.0]]),
            "the pivots, in time order"
        );
        // A ladder's rungs and its anchor pair are the measurement itself.
        let wrapped = as_concept_event(&ev(
            EventKind::FibRetracement,
            EventGeometry {
                points: Vec::new(),
                rungs: vec![(0.618, 98.0), (0.65, 97.5)],
                anchors: Some((10, 100.0, 20, 96.0)),
            },
        ))
        .expect("a retracement wraps");
        assert_eq!(
            wrapped.evidence["rungs"],
            serde_json::json!([[0.618, 98.0], [0.65, 97.5]])
        );
        assert_eq!(
            wrapped.evidence["anchors"],
            serde_json::json!([10, 100.0, 20, 96.0])
        );
        // A geometry-less event keeps the wire it always had: no empty keys.
        let bare = as_concept_event(&ev(
            EventKind::DoubleTopBottom,
            EventGeometry::path(Vec::new()),
        ))
        .expect("wraps");
        assert!(
            bare.evidence.get("points").is_none(),
            "an empty rig adds no key"
        );
        assert!(bare.evidence.get("rungs").is_none());
        assert!(bare.evidence.get("anchors").is_none());
    }

    #[test]
    fn declared_parameter_defaults_are_the_engine_defaults() {
        use analytics_core::events::EventConfig;
        let engine = EventConfig::default();
        let default_of = |id: &str, name: &str| {
            concept_registry()
                .iter()
                .find(|c| c.id == id)
                .and_then(|c| c.parameters.iter().find(|p| p.name == name))
                .map(|p| p.default)
        };
        // A declared default replayed at another value is a catalog that lies:
        // the audit measured 10 declared / 3 drawn. Every declared default must
        // equal the engine's own.
        for id in ["smc.bos", "smc.choch", "smc.liquidity_sweep"] {
            assert_eq!(
                default_of(id, "swing_lookback"),
                Some(engine.structure_lookback as f64),
                "{id} draws the engine's swing lookback"
            );
        }
        assert_eq!(
            default_of("smc.fvg", "fvg_min_fraction"),
            Some(engine.fvg_min_fraction)
        );
        assert_eq!(
            default_of("volume.spike", "spike_multiple"),
            Some(engine.volume_multiplier)
        );
        assert_eq!(
            default_of("order_flow.delta_shift", "spike_multiple"),
            Some(engine.delta_multiplier)
        );
        // The gap lifecycle variants read no config: a declared knob there would
        // promise tuning that changes nothing.
        for id in ["smc.ifvg", "smc.bpr"] {
            let spec = concept_registry()
                .iter()
                .find(|c| c.id == id)
                .expect("registered");
            assert!(spec.parameters.is_empty(), "{id} declares no parameters");
        }
    }
}
