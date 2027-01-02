//! Slave adapters over existing analytics components.

pub mod concepts;
/// Alchemist MSNR setup adapter.
pub mod alchemist;
/// APA Trading Physiology setup adapter.
pub mod apa;
pub mod disciplines;
/// Runtime-registered (data-defined) slaves.
pub mod dynamic;
pub mod flipping_markets;
pub mod heatmap;
pub mod kronos;
pub mod markov;
pub mod models;
pub mod orderflow;
pub mod research;
pub mod scanner;

use crate::runner::Slave;

/// Default v1 slave set (all configured slaves).
#[must_use]
pub fn default_slaves() -> Vec<Box<dyn Slave>> {
    let mut slaves: Vec<Box<dyn Slave>> = Vec::new();
    slaves.extend(disciplines::all());
    slaves.push(Box::new(heatmap::HeatmapSlave));
    slaves.push(Box::new(markov::MarkovHierarchySlave));
    slaves.push(Box::new(scanner::ScannerSetupSlave));
    slaves.push(Box::new(research::ResearchLabSlave));
    slaves.push(Box::new(kronos::KronosSlave));
    slaves.extend(concepts::all());
    slaves.extend(orderflow::all());
    slaves.push(Box::new(models::StrategyIntelligenceSlave));
    slaves.push(Box::new(models::SpecializedStrategySlave));
    slaves.push(Box::new(alchemist::AlchemistSlave));
    slaves.push(Box::new(apa::ApaSlave));
    slaves.push(Box::new(flipping_markets::FlippingMarketsSlave));
    slaves.push(Box::new(models::StateSpaceCouplingSlave));
    slaves.push(Box::new(models::ResearchComplexitySlave));
    slaves.push(Box::new(models::ResearchAdvancedSlave));
    slaves.push(Box::new(models::NeuroMarketSlave));
    slaves.push(Box::new(models::CausalDiscoverySlave));
    slaves.push(Box::new(models::MicrostructureExecutionSlave));
    slaves.push(Box::new(models::AgentSimulationSlave));
    slaves.push(Box::new(models::OptionsPositioningSlave));
    slaves.push(Box::new(models::TrainedModelSlave));
    slaves.push(Box::new(models::NeuralResearchSlave));
    slaves
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_roster_matches_adapters_without_duplicates() {
        use std::collections::BTreeSet;
        let adapters = default_slaves();
        let ids: BTreeSet<_> = adapters.iter().map(|s| s.id()).collect();
        assert_eq!(ids.len(), adapters.len());
        let specs = crate::config::default_v1_slaves();
        let configured: BTreeSet<_> = specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(configured.len(), specs.len());
        assert_eq!(ids, configured);
        for spec in &specs {
            if spec.kind == crate::config::SlaveKind::Context {
                assert!(!spec.vote_eligible, "{} must be context only", spec.id);
            }
        }
    }
    #[test]
    fn includes_all_concept_families() {
        let ids: Vec<_> = default_slaves().into_iter().map(|s| s.id().to_string()).collect();
        for id in [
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
            "heatmap_confluence",
        ] {
            assert!(ids.iter().any(|x| x == id), "missing {id}");
        }
    }
}
