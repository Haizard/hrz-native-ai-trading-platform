//! Platform-owned algorithmic trading bot contracts and orchestration.
//!
//! This crate is isolated from user-owned bots (`db::bots` / bot_routes).
//! It defines the master/slave analysis contracts used by the platform algo bot.
//! Phase 1 provides contracts/config only (no scheduler, no execution).

#![deny(missing_docs)]

pub mod adapters;
pub mod backtest;
pub mod config;
pub mod executor;
pub mod fusion;
pub mod live;
pub mod master;
pub mod microstructure;
pub mod metrics;
pub mod portfolio;
pub mod replay;
pub mod runner;
pub mod service;
pub mod slave;
pub mod training;

pub use config::{
    BotMode, BotStatus, PlatformBotConfig, RiskLimits, SlaveKind, SlaveSpec, SymbolUniverse,
};
pub use executor::{
    execute_paper_decision, manage_hedge_leg, ExecutionOutcome, ExecutionStatus, HedgeRule,
    OrderAction, OrderIntent, OrderSide, PaperExecutionConfig, PriceBar, DEFAULT_PAPER_CAPITAL,
};
pub use fusion::{fuse_reports, CategoryQuorum, CategoryWeights, FusionPolicy};
pub use master::{MasterDecision, TradeDecision};
pub use portfolio::{
    utc_day_start_ns, ClosedTrade, OpenPosition, Portfolio, PositionLeg, PositionSide,
};
pub use replay::{replay_stored_decision, ReplayComparison};
pub use runner::{run_slaves, run_slaves_observed, Slave, SlaveContext};
pub use service::{
    analyze_symbol, analyze_symbol_with_context, analyze_symbol_with_metrics,
    analyze_symbol_with_policy, analyze_symbol_with_research,
    analyze_symbol_with_research_and_slaves,
};
pub use slave::{FrameFinding, SlaveDirection, SlaveReport};
pub use backtest::{
    generate_candidates, run_backtest, run_search, run_search_with_progress,
    BacktestExecutionConfig, BacktestMetrics,
    BacktestObjective, BacktestReport, BacktestRequest, SearchReport, SearchRequest,
    StrategyCandidate,
};
