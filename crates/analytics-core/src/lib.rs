//! # `analytics-core`
//!
//! The deterministic heart of the platform (principle #1 in
//! `00-VISION-AND-PRINCIPLES.md`).
//!
//! Every trading calculation the platform performs lives here **once** and is
//! reused by the backend, the WASM frontend, the backtester and the sandbox.
//! That is what guarantees:
//!
//! > what you see on the chart == what the backtester tested == what the bot executed
//!
//! ## Hard constraints
//!
//! * No `async`, no network, no filesystem, no database access.
//! * Every function is pure: same input => same output.
//! * Must compile unchanged for `wasm32-unknown-unknown`.
//!
//! ## Module map
//!
//! | Module | Answers |
//! |---|---|
//! | [`delta`] | who was aggressive in this candle |
//! | [`cvd`] | is aggression accumulating or diverging from price |
//! | [`vwap`] | where is the volume-weighted fair price |
//! | [`volume_profile`] | at which prices did volume actually trade |
//! | [`footprint`] | bid vs ask volume at every price inside a candle |
//! | [`imbalance`] | where is one side overwhelming the other |
//! | [`absorption`] | where is aggression failing to move price |
//! | [`liquidity`] | where are the resting stops |
//! | [`market_structure`] | swing points, BOS and CHoCH |
//! | [`indicators`] | SMA, EMA, RSI, ATR |
//! | [`state`] | the `MarketState` aggregate the AI agent's tools return |
//!
//! ## Conventions
//!
//! * Timestamps are unix **nanoseconds, UTC**.
//! * Indicators return `Option<f64>` with `None` for the warm-up period rather
//!   than `NaN` -- `NaN` would propagate silently into the Strategy DSL and
//!   into order sizing.
//! * Functions are pure and allocation-light; nothing here holds a lock or
//!   keeps hidden global state.
//!
//! See `docs/05-ANALYTICS-ENGINE.md`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod absorption;
pub mod alchemist;
pub mod apa;
pub mod advanced_research;
pub mod bar_delta;
pub mod candlesticks;
pub mod causal_discovery;
pub mod complexity_methods;
pub mod concepts;
pub mod continuous_learning;
pub mod cross_scale;
pub mod cvd;
pub mod delta;
pub mod disciplines;
pub mod error;
pub mod events;
pub mod fibonacci;
pub mod flipping_markets;
pub mod footprint;
pub mod forecast;
pub mod harmonics;
pub mod hierarchical_state_space;
pub mod hierarchy;
pub mod iceberg;
pub mod ict_models;
pub mod imbalance;
pub mod indicator_heatmap;
pub mod indicator_series;
pub mod indicator_signals;
pub mod indicators;
pub mod liquidity;
pub mod liquidity_forensics;
pub mod market_conclusion;
pub mod market_mechanics;
pub mod market_state_discovery;
pub mod market_structure;
pub mod multiplier;
pub mod multiscale;
pub mod neuro_market;
pub mod opportunity_memory;
pub mod opportunity_scanner;
pub mod options_positioning;
pub mod patterns;
pub mod probability_calibration;
pub mod profile_memory;
pub mod regime;
pub mod regime_ensemble;
pub mod regions;
pub mod resample;
pub mod research_lab;
pub mod research_methods;
pub mod risk;
pub mod rsi_divergence;
pub mod rsi_pca;
pub mod sessions;
pub mod size_classes;
pub mod smt;
pub mod specialized_strategies;
pub mod sr_zones;
pub mod state;
pub mod strategy_discovery;
pub mod strategy_intelligence;
pub mod top_down_indicators;
pub mod top_down_specialists;
pub mod tpo;
pub mod types;
pub mod validation;
pub mod volume_profile;
pub mod volume_score;
pub mod vpin;
pub mod vwap;

pub use absorption::{detect_absorption, AbsorptionConfig, AbsorptionEvent};
pub use advanced_research::{
    analyze_cross_scale as analyze_advanced_cross_scale, analyze_frame as analyze_advanced_frame,
    copula_dependence, random_matrix_report, spectral_graph_report, AdvancedFrameReport,
    CopulaDependenceReport, CrossScaleAdvancedReport, CrossScaleCopulaReport,
    InformationGeometryReport, KoopmanReport, MpcReport, OptimalTransportReport,
    PathSignatureReport, RandomMatrixReport, SpectralGraphReport, StochasticVolatilityReport,
    SurvivalReport, SymbolicRegressionReport, TopologyReport,
};
pub use bar_delta::{bar_delta_stats, bar_delta_stats_window, BarDeltaStats};
pub use causal_discovery::{
    discover_lagged_causal_candidates, CausalCandidateEdge, CausalDiscoveryConfig,
    CausalDiscoveryError, CausalDiscoveryReport,
};
pub use complexity_methods::{
    hawkes_from_returns, hawkes_from_trades, market_network, multifractal_exponents,
    recurrence_quantification, rough_volatility, HawkesConfig, HawkesEventConfig,
    HawkesEventReport, HawkesReport, MultifractalReport, RecurrenceReport, RoughVolatilityReport,
    TransmissionEdge,
};
pub use concepts::{
    detect as detect_concept, validate as validate_concept, Compare, Concept, Requirement,
    Selector, SelectorKind, MAX_WINDOW, MIN_WINDOW,
};
pub use continuous_learning::{
    detect_drift, evaluate_promotion, DriftConfig, DriftReport, OutcomeLog, PredictionRecord,
    PromotionDecision, SettledOutcome,
};
pub use cross_scale::{
    measure_dependency, reconstruct as reconstruct_multiscale, BarState, CrossScaleDependency,
    MultiscaleReconstruction, ReconstructedFrame,
};
pub use cvd::{calculate_cvd, detect_cvd_divergence, Cvd, CvdDivergence};
pub use delta::{calculate_delta, calculate_delta_from_trades, calculate_deltas, DeltaReading};
pub use disciplines::{
    all_disciplines, analyze_bayesian, analyze_bayesian_online, analyze_change_point,
    analyze_hidden_state, analyze_hierarchy, analyze_information, analyze_nonlinear,
    analyze_representation, analyze_rough_volatility, analyze_statistical, analyze_structure,
    analyze_volatility, MIN_BARS,
};
pub use error::AnalyticsError;
pub use footprint::{
    build_footprint, build_footprint_for_candle, build_footprint_from_candle, build_footprints,
    FootprintCandle,
};
pub use hierarchical_state_space::{
    analyze_coupled_states, switching_kalman, CoupledStateConfig, CoupledStateResult, FrameStates,
    LatentState,
};
pub use hierarchy::{
    AnalyticalEvidence, CalibrationStatus, CrossTimeframeRelationship, Direction,
    DirectionDistribution, DisciplineId, HierarchicalAnalyzer, MarketStateKind,
    MultiscaleAnalysisResult, OpportunityCandidate, RelationshipKind, TimeframeAnalysis,
    UncertaintyReport, VolatilityState,
};
pub use iceberg::{detect_icebergs, IcebergConfig, IcebergEvent};
pub use imbalance::{detect_imbalances, detect_imbalances_with, ImbalanceConfig, ImbalanceEvent};
pub use liquidity::{
    detect_liquidity_levels, detect_liquidity_levels_with, LiquidityConfig, LiquidityKind,
    LiquidityLevel,
};
pub use liquidity_forensics::{
    analyze_liquidity_forensics, observe_book, BookObservation, LiquidityForensics,
};
pub use market_conclusion::{
    consolidate_market_conclusion, CalibrationAvailability, CalibrationFrameAvailability,
    ConceptAlignment, ConsolidatedMarketConclusion, MarketConclusionStatus, MarkovAlignment,
    MarkovEvidence, ScannerAlignment, SpecialistEvidenceAlignment, SpecializedAlignment,
    StructureAlignment,
};
pub use market_mechanics::{
    cross_market_transfer_entropy, estimate_dealer_state, estimate_participant_mix,
    simulate_participants, DealerState, ParticipantMix, SimulationConfig,
};
pub use market_state_discovery::{
    discover_market_states, AuctionBehavior, AuctionBehaviorKind, DiscoveredPriceZone,
    HierarchicalStateRelation, HigherStateContext, HistoricalTransition,
    MarketStateDiscoveryConfig, MarketStateDiscoveryReport, MarketStateFrameReport,
    PriceZoneSource, SessionInteraction, SessionRangeBehavior, SessionSummary, StateAssessment,
    StateMetrics, TransitionValidation, ZoneRelation,
};
pub use market_structure::{
    detect_market_structure, BreakKind, MarketStructure, StructureBreak, StructureConfig,
    SwingKind, SwingPoint, Trend,
};
pub use multiscale::{
    DataQuality, FrameAvailability, MultiTimeframeObservation, TimeframeObservation,
};
pub use neuro_market::{
    encode as encode_market, masked_reconstruction_error, similarity as representation_similarity,
    MarketRepresentation, RepresentationConfig,
};
pub use opportunity_memory::{OpportunityMemory, RememberedOpportunity};
pub use opportunity_scanner::{
    expected_value, monitor_setup, scan_instrument, ExecutionCost, InstrumentIntelligenceProfile,
    InstrumentProfile, InstrumentRegistry, RequiredData, ScanRecommendation, ScanVerdict,
    ScreeningLevel, SetupExpectedValue, SetupLifecycle, SetupProposal,
};
pub use options_positioning::{analyze_positioning, OptionStrike, OptionsChain, PositioningReport};
pub use patterns::{detect_patterns, PatternConfig, PatternDirection, PatternKind, PatternMatch};
pub use probability_calibration::{
    empirical_calibration, empirical_calibration_by_timeframe, CalibrationObservation,
    CalibrationReport, MultiTimeframeCalibrationReport, TimeframeCalibrationFrame,
    TimeframeCalibrationObservation,
};
pub use profile_memory::{build_profile_memory, LevelDeltaVisit, LevelMemory, ProfileMemory};
pub use regime_ensemble::{
    fuse_fixed_regime_evidence, RegimeDirectionalEvidence, RegimeEvidenceSource,
    RegimeFusionReport, RegimeWeightedVote,
};
pub use regions::{detect_zones, Region, RegionKind, ZoneConfig};
pub use resample::{resample, resample_all};
pub use research_lab::{
    run_lab, LabConfig, LabFinding, LabFrameReport, LabReport, ScenarioSummary, ENGINE_NAMES,
};
pub use research_methods::{
    bocpd, conditional_mutual_information, egarch, extreme_value_tail, hurst_exponent,
    jump_process, jump_process_by_timeframe, particle_filter, particle_filter_distribution,
    permutation_transfer_entropy, recurrence_rate, split_conformal_interval, transfer_entropy,
    wavelet_energy, wavelet_multiresolution, ConformalInterval, ExtremeValueReport,
    InformationSignificance, JumpProcessReport, ParticleFilterStep, TimeframeJumpProcessReport,
    WaveletScaleEnergy,
};
pub use rsi_divergence::{
    latest_rsi_divergence, rsi_divergences, rsi_series, RsiDivergence, RsiDivergenceConfig,
    RsiDivergenceKind, DEFAULT_OVERBOUGHT, DEFAULT_OVERSOLD,
};
pub use sessions::{
    minute_of_day, session_of, SessionEngine, SessionKind, SessionWindow, MINUTES_PER_DAY,
};
pub use size_classes::{
    calculate_cvd_by_size, calculate_volume_profile_for_class, delta_by_size,
    delta_by_size_per_candle, SizeClass, SizeClassConfig, SizeClassCvdPoint, SizeDeltaBreakdown,
};
pub use specialized_strategies::{
    analyze_specialized_ladder, boom_crash, candle_range_theory, msnr, strategy_for_symbol,
    SpecializedFrameResult, SpecializedLadderReport, SpecializedLadderStatus, SpecializedSetup,
    SpecializedStrategy,
};
pub use sr_zones::{detect_sr_zones, SrKind, SrZone, SrZoneConfig};
pub use state::{
    build_market_state, MarketState, MarketStateConfig, ProfileBasis, StateProvenance,
};
pub use strategy_discovery::{
    validate_discovered_rules, CandidateRule, DiscoveryConfig, RuleObservation, RuleValidation,
};
pub use strategy_intelligence::{
    discover_strategies, evaluate_policy, unify_opportunities, ChartIntelligenceConfig,
    DiscoveredStrategy, PolicyDecision, StrategyPolicy, UnifiedOpportunity,
};
pub use top_down_indicators::{
    analyze_top_down_families, FamilyFrameRelation, TopDownFamilyAnalysis, TopDownFamilyFrame,
    TopDownFamilyStatus, TopDownIndicatorAnalysis, TopDownIndicatorStatus,
};
pub use top_down_specialists::{
    analyze_top_down_specialists, LiquidityFrameEvidence, OrderFlowFrameEvidence,
    PatternFrameEvidence, SpecialistAnalysisConfig, SpecialistFrame, SpecialistFrameInput,
    SpecialistFrameRelation, SpecialistStatus, TopDownSignal, TopDownSpecialistReport,
    ZoneFrameEvidence,
};
pub use types::{
    Candle, FootprintCell, OrderBookLevel, OrderBookSnapshot, ProviderQuoteKind,
    ProviderQuoteSnapshot, ProviderTick, Side, Timeframe, Trade,
};
pub use validation::{
    classify_regime, compare_disciplines, compare_hierarchies, split_for,
    DisciplineCompetitionEntry, ForwardOutcome, Regime, RegimeReport, SplitCounts, SplitKind,
    ValidationConfig, ValidationReport, VariantReport,
};
pub use volume_profile::{
    calculate_volume_profile, calculate_volume_profile_from_candles, round_bucket, VolumeNode,
    VolumeProfile,
};
pub use volume_score::{latest_volume_score, volume_scores, VolumeScoreConfig};
pub use vpin::{
    bucket_imbalances, calculate_vpin_series, latest_vpin, BucketImbalance, VpinConfig, VpinPoint,
};
pub use vwap::{calculate_anchored_vwap, calculate_vwap, calculate_vwap_from_trades, Vwap};

/// The pieces almost every consumer needs, in one import.
///
/// ```
/// use analytics_core::prelude::*;
/// ```
pub mod prelude {
    pub use crate::absorption::{detect_absorption, AbsorptionConfig, AbsorptionEvent};
    pub use crate::cvd::{calculate_cvd, detect_cvd_divergence, Cvd, CvdDivergence};
    pub use crate::delta::{calculate_delta, calculate_deltas, DeltaReading};
    pub use crate::error::AnalyticsError;
    pub use crate::footprint::{build_footprints, FootprintCandle};
    pub use crate::imbalance::{detect_imbalances, ImbalanceConfig, ImbalanceEvent};
    pub use crate::indicators::{atr, bollinger, ema, macd, rsi, sma, true_range};
    pub use crate::liquidity::{detect_liquidity_levels, LiquidityLevel};
    pub use crate::market_structure::{detect_market_structure, BreakKind, MarketStructure, Trend};
    pub use crate::patterns::{detect_patterns, PatternKind, PatternMatch};
    pub use crate::resample::{resample, resample_all};
    pub use crate::state::{build_market_state, MarketState, MarketStateConfig};
    pub use crate::types::{Candle, FootprintCell, Side, Timeframe, Trade};
    pub use crate::volume_profile::{calculate_volume_profile, VolumeProfile};
    pub use crate::vwap::{calculate_vwap, typical_price};
}
