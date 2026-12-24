//! Master decision contracts.

use serde::{Deserialize, Serialize};

use crate::slave::SlaveReport;

/// Final decision from the master fusion/risk policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TradeDecision {
    /// Buy / long intent.
    Buy,
    /// Sell / short intent.
    Sell,
    /// Wait for more clarity.
    Wait,
    /// Explicit no-trade (risk/data/conflict gate).
    NoTrade,
}

/// Auditable master decision for one symbol at one run moment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MasterDecision {
    /// Symbol.
    pub symbol: String,
    /// Observation timestamp (unix ns).
    pub as_of_ns: i64,
    /// Final decision.
    pub decision: TradeDecision,
    /// Fused score (not probability).
    pub score: f64,
    /// Decision confidence/quality 0..1 (not win probability).
    pub confidence: f64,
    /// Slaves used in fusion.
    pub used_sources: Vec<String>,
    /// Slaves ignored (unavailable/invalid/non-voting/context).
    pub ignored_sources: Vec<String>,
    /// Material disagreements.
    pub disagreements: Vec<String>,
    /// Structured explanation/audit payload.
    #[serde(default)]
    pub explanation: serde_json::Value,
    /// Full slave reports for audit.
    #[serde(default)]
    pub slave_reports: Vec<SlaveReport>,
}

impl MasterDecision {
    /// Construct a no-trade decision.
    pub fn no_trade(symbol: impl Into<String>, as_of_ns: i64, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            symbol: symbol.into(),
            as_of_ns,
            decision: TradeDecision::NoTrade,
            score: 0.0,
            confidence: 0.0,
            used_sources: Vec::new(),
            ignored_sources: Vec::new(),
            disagreements: Vec::new(),
            explanation: serde_json::json!({"reason": reason}),
            slave_reports: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_trade_default() {
        let d = MasterDecision::no_trade("BTCUSDT", 123, "missing data");
        assert_eq!(d.decision, TradeDecision::NoTrade);
        assert_eq!(d.symbol, "BTCUSDT");
        assert_eq!(d.as_of_ns, 123);
    }
}
