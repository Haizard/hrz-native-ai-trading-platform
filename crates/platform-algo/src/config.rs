//! Configuration contracts for the platform algo bot.

use serde::{Deserialize, Serialize};

use crate::fusion::FusionPolicy;

/// Trading mode for the platform bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotMode {
    /// Simulated fills/PnL. Default for v1.
    Paper,
    /// Real orders (gated, phase 6).
    Live,
}

/// Bot lifecycle status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotStatus {
    /// Eligible to run on schedule.
    Active,
    /// Paused by operator; no runs/orders.
    Paused,
    /// Hard-stopped; no runs/orders until explicit reset.
    Killed,
}

/// Symbol universe definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SymbolUniverse {
    /// Explicit configured list (recommended v1).
    Watchlist {
        /// Symbols, e.g. ["BTCUSDT", "ETHUSDT"].
        symbols: Vec<String>,
    },
}

/// Risk limits enforced before any order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskLimits {
    /// Max daily loss as percent of capital/equity.
    pub max_daily_loss_pct: f64,
    /// Max position size as percent of capital/equity.
    pub max_position_pct: f64,
    /// Max concurrent open positions.
    pub max_open_positions: u32,
    /// Cooldown per symbol after a trade/decision, seconds.
    pub symbol_cooldown_sec: u64,
    /// Require data quality to be acceptable.
    pub require_data_quality: bool,
}

impl Default for RiskLimits {
    fn default() -> Self {
        Self {
            max_daily_loss_pct: 2.0,
            max_position_pct: 5.0,
            max_open_positions: 3,
            symbol_cooldown_sec: 300,
            require_data_quality: true,
        }
    }
}

/// Whether a slave can vote on trade direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlaveKind {
    /// Directional/model evidence.
    Model,
    /// Concept-family evidence.
    Concept,
    /// Order-flow/microstructure evidence.
    Orderflow,
    /// Setup candidate generator.
    Setup,
    /// Context only (must not vote).
    Context,
}

/// Configuration for one slave.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlaveSpec {
    /// Stable slave id (e.g. "structure", "concept_smc").
    pub id: String,
    /// Category/kind.
    pub kind: SlaveKind,
    /// Whether this slave is enabled.
    pub enabled: bool,
    /// Whether this slave may vote in fusion.
    pub vote_eligible: bool,
    /// Timeout for this slave, milliseconds.
    pub timeout_ms: u64,
}

impl SlaveSpec {
    /// Create an enabled voting slave spec.
    pub fn voting(id: impl Into<String>, kind: SlaveKind) -> Self {
        Self {
            id: id.into(),
            kind,
            enabled: true,
            vote_eligible: true,
            timeout_ms: 10_000,
        }
    }

    /// Create an enabled non-voting context slave spec.
    pub fn context(id: impl Into<String>, kind: SlaveKind) -> Self {
        Self {
            id: id.into(),
            kind,
            enabled: true,
            vote_eligible: false,
            timeout_ms: 15_000,
        }
    }
}

/// Platform algo bot configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlatformBotConfig {
    /// Bot name.
    pub name: String,
    /// Paper or live mode.
    pub mode: BotMode,
    /// Venue identifier (e.g. "binance").
    pub venue: String,
    /// Bot status.
    pub status: BotStatus,
    /// Symbol universe to scan.
    pub universe: SymbolUniverse,
    /// Top-down ladder, coarsest -> finest (e.g. ["4h","1h","15m","5m"]).
    pub ladder: Vec<String>,
    /// Schedule cadence in seconds (v1 default 300).
    pub cadence_sec: u64,
    /// Platform capital allocated (quote currency units).
    pub capital: f64,
    /// Risk limits.
    pub risk: RiskLimits,
    /// Global kill switch.
    pub kill_switch: bool,
    /// Platform broker account reference (phase 4/6).
    pub broker_account_ref: Option<String>,
    /// Selected Deriv options account id chosen by the operator.
    #[serde(default)]
    pub deriv_account_id: Option<String>,
    /// Selected Deriv environment (`demo` or `real`).
    #[serde(default)]
    pub deriv_environment: Option<String>,
    /// Slaves to run.
    pub slaves: Vec<SlaveSpec>,
    /// Fusion/risk policy (threshold, quorum, category weights, LTF trigger).
    #[serde(default)]
    pub fusion: FusionPolicy,
}

impl PlatformBotConfig {
    /// Default v1 paper config for a watchlist.
    pub fn paper_v1(name: impl Into<String>, venue: impl Into<String>, symbols: Vec<String>) -> Self {
        Self {
            name: name.into(),
            mode: BotMode::Paper,
            venue: venue.into(),
            status: BotStatus::Paused,
            universe: SymbolUniverse::Watchlist { symbols },
            ladder: vec!["4h".into(), "1h".into(), "15m".into(), "5m".into()],
            cadence_sec: 300,
            capital: crate::executor::DEFAULT_PAPER_CAPITAL,
            risk: RiskLimits::default(),
            kill_switch: false,
            broker_account_ref: None,
            deriv_account_id: None,
            deriv_environment: None,
            slaves: default_v1_slaves(),
            fusion: FusionPolicy::default(),
        }
    }
}

/// Default v1 slave roster: all model/concept/microstructure slaves + non-voting context.
pub fn default_v1_slaves() -> Vec<SlaveSpec> {
    vec![
        // Discipline/model
        SlaveSpec::voting("structure", SlaveKind::Model),
        SlaveSpec::voting("hidden_state", SlaveKind::Model),
        SlaveSpec::voting("bayesian", SlaveKind::Model),
        SlaveSpec::voting("volatility", SlaveKind::Model),
        SlaveSpec::voting("information", SlaveKind::Model),
        SlaveSpec::voting("change_point", SlaveKind::Model),
        SlaveSpec::voting("statistical", SlaveKind::Model),
        SlaveSpec::voting("markov_hierarchy", SlaveKind::Model),
        SlaveSpec::voting("heatmap_confluence", SlaveKind::Model),
        SlaveSpec::voting("scanner_setup", SlaveKind::Setup),
        SlaveSpec::context("research_lab", SlaveKind::Context),
        SlaveSpec { vote_eligible: false, ..SlaveSpec::voting("kronos", SlaveKind::Model) },
        SlaveSpec::voting("specialized_strategy", SlaveKind::Setup),
        SlaveSpec { vote_eligible: false, ..SlaveSpec::voting("alchemist_msnr", SlaveKind::Setup) },
        SlaveSpec { vote_eligible: false, ..SlaveSpec::voting("apa_trading_physiology", SlaveKind::Setup) },
        SlaveSpec { vote_eligible: false, ..SlaveSpec::voting("flipping_markets", SlaveKind::Setup) },
        SlaveSpec::context("strategy_intelligence", SlaveKind::Context),
        SlaveSpec::context("state_space_coupling", SlaveKind::Context),
        SlaveSpec::context("research_complexity", SlaveKind::Context),
        SlaveSpec::context("research_advanced", SlaveKind::Context),
        SlaveSpec::context("neuro_market", SlaveKind::Context),
        SlaveSpec::context("research_causal", SlaveKind::Context),
        SlaveSpec::context("research_options", SlaveKind::Context),
        SlaveSpec::context("agent_simulation", SlaveKind::Context),
        SlaveSpec::context("microstructure_execution", SlaveKind::Context),
        SlaveSpec::context("trained_model", SlaveKind::Context),
        SlaveSpec { vote_eligible: false, ..SlaveSpec::voting("neural_research", SlaveKind::Model) },
        // Concepts (all families; SMC and candles split into sub-families)
        SlaveSpec::voting("concept_smc_structure", SlaveKind::Concept),
        SlaveSpec::voting("concept_smc_zones", SlaveKind::Concept),
        SlaveSpec::voting("concept_smc_ict_models", SlaveKind::Concept),
        SlaveSpec::voting("concept_price_action", SlaveKind::Concept),
        SlaveSpec::voting("concept_chart_patterns", SlaveKind::Concept),
        SlaveSpec::voting("concept_candles_reversal", SlaveKind::Concept),
        SlaveSpec::voting("concept_candles_continuation", SlaveKind::Concept),
        SlaveSpec::voting("concept_candles_indecision", SlaveKind::Concept),
        SlaveSpec::voting("concept_volume", SlaveKind::Concept),
        SlaveSpec::voting("concept_session", SlaveKind::Concept),
        SlaveSpec::voting("concept_harmonics", SlaveKind::Concept),
        SlaveSpec::voting("concept_fib", SlaveKind::Concept),
        SlaveSpec::voting("concept_supply_demand", SlaveKind::Concept),
        SlaveSpec::voting("concept_indicators", SlaveKind::Concept),
        SlaveSpec::voting("concept_order_flow", SlaveKind::Concept),
        SlaveSpec::voting("concept_econ", SlaveKind::Concept),
        // Microstructure / order flow
        SlaveSpec::voting("orderflow_footprint_imbalance", SlaveKind::Orderflow),
        SlaveSpec::voting("orderflow_absorption", SlaveKind::Orderflow),
        SlaveSpec::voting("orderflow_delta_cvd", SlaveKind::Orderflow),
        SlaveSpec::voting("orderflow_vpin", SlaveKind::Orderflow),
        SlaveSpec::voting("liquidity_sweeps_zones", SlaveKind::Orderflow),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_v1_has_all_concept_families() {
        let slaves = default_v1_slaves();
        let concept: Vec<_> = slaves
            .iter()
            .filter(|s| s.kind == SlaveKind::Concept)
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(
            concept,
            vec![
                "concept_smc_structure",
                "concept_smc_zones",
                "concept_smc_ict_models",
                "concept_price_action",
                "concept_chart_patterns",
                "concept_candles_reversal",
                "concept_candles_continuation",
                "concept_candles_indecision",
                "concept_volume",
                "concept_session",
                "concept_harmonics",
                "concept_fib",
                "concept_supply_demand",
                "concept_indicators",
                "concept_order_flow",
                "concept_econ",
            ]
        );
    }

    #[test]
    fn context_slaves_do_not_vote() {
        for slave in default_v1_slaves() {
            if slave.id == "research_lab" {
                assert!(!slave.vote_eligible);
                assert_eq!(slave.kind, SlaveKind::Context);
            }
        }
    }
}
