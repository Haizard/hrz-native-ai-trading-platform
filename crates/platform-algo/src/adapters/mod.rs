//! Slave adapters over existing analytics components.

pub mod concepts;
pub mod disciplines;
pub mod heatmap;
pub mod kronos;
pub mod markov;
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
    slaves
}

#[cfg(test)]
mod tests {
    use super::*;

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
