//! Deterministic replay of persisted platform decisions.
//!
//! Raw trades are not persisted (`docs/04`) and candles are not stored, so a
//! replay audits the *analysis stage inputs* that were recorded for a run:
//! the per-slave reports (`platform_slave_reports.report`). Re-fusing those
//! reports under the current [`FusionPolicy`] proves whether the master
//! decision and score are reproducible from what was persisted, and surfaces
//! every difference when the policy or stored decision changed.
//!
//! Re-running adapters from historical candles/ticks is out of scope because
//! that input is not retained; the persisted slave reports are the recorded
//! evidence record for audit.

use serde::{Deserialize, Serialize};

use crate::fusion::{fuse_reports, FusionPolicy};
use crate::master::{MasterDecision, TradeDecision};
use crate::slave::SlaveReport;

/// Result of replaying one stored symbol decision from persisted slave reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayComparison {
    /// Symbol.
    pub symbol: String,
    /// Observation timestamp (unix ns).
    pub as_of_ns: i64,
    /// Stored decision string (`BUY` | `SELL` | `WAIT` | `NO_TRADE`).
    pub stored_decision: String,
    /// Replayed decision.
    pub replayed_decision: TradeDecision,
    /// Stored fused score.
    pub stored_score: f64,
    /// Replayed fused score.
    pub replayed_score: f64,
    /// Whether decision and score (within 1e-6) match.
    pub matched: bool,
    /// Human-readable differences; empty when `matched`.
    pub differences: Vec<String>,
    /// Full replayed master decision (including explanations and reports).
    pub replayed: MasterDecision,
}

/// Replay a stored decision from recorded slave reports under `policy`.
#[must_use]
pub fn replay_stored_decision(
    symbol: &str,
    as_of_ns: i64,
    stored_decision: &str,
    stored_score: f64,
    reports: &[SlaveReport],
    policy: FusionPolicy,
    kill_switch: bool,
) -> ReplayComparison {
    let replayed = fuse_reports(symbol, as_of_ns, reports, policy, kill_switch);
    let replayed_label = match replayed.decision {
        TradeDecision::Buy => "BUY",
        TradeDecision::Sell => "SELL",
        TradeDecision::Wait => "WAIT",
        TradeDecision::NoTrade => "NO_TRADE",
    };
    let mut differences = Vec::new();
    if !stored_decision.eq_ignore_ascii_case(replayed_label) {
        differences.push(format!(
            "decision stored={stored_decision} replayed={replayed_label}"
        ));
    }
    if (stored_score - replayed.score).abs() > 1e-6 {
        differences.push(format!(
            "score stored={stored_score:.6} replayed={:.6}",
            replayed.score
        ));
    }
    ReplayComparison {
        symbol: symbol.to_string(),
        as_of_ns,
        stored_decision: stored_decision.to_string(),
        replayed_decision: replayed.decision,
        stored_score,
        replayed_score: replayed.score,
        matched: differences.is_empty(),
        differences,
        replayed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slave::{FrameFinding, SlaveDirection};

    fn frame(tf: &str, bias: SlaveDirection, strength: f64) -> FrameFinding {
        FrameFinding {
            timeframe: tf.to_string(),
            bias,
            strength,
            notes: Vec::new(),
            metrics: serde_json::Value::Null,
        }
    }

    fn bullish(id: &str) -> SlaveReport {
        SlaveReport {
            slave_id: id.to_string(),
            symbol: "BTCUSDT".to_string(),
            as_of_ns: 42,
            ladder: vec!["4h".into(), "1h".into(), "15m".into(), "5m".into()],
            direction: SlaveDirection::Bullish,
            strength: 0.8,
            confidence: 0.8,
            vote_eligible: true,
            veto: false,
            per_frame: vec![
                frame("4h", SlaveDirection::Bullish, 0.8),
                frame("1h", SlaveDirection::Bullish, 0.8),
                frame("15m", SlaveDirection::Bullish, 0.7),
                frame("5m", SlaveDirection::Bullish, 0.7),
            ],
            cross_frame: serde_json::Value::Null,
            setup: None,
            data_quality: serde_json::json!({"ok": true}),
            limitations: Vec::new(),
            evidence: Vec::new(),
        }
    }

    #[test]
    fn replay_matches_the_original_fusion() {
        let reports = vec![
            bullish("structure"),
            bullish("hidden_state"),
            bullish("concept_smc"),
        ];
        let original = fuse_reports(
            "BTCUSDT",
            42,
            &reports,
            FusionPolicy::default(),
            false,
        );
        let stored = match original.decision {
            TradeDecision::Buy => "BUY",
            TradeDecision::Sell => "SELL",
            TradeDecision::Wait => "WAIT",
            TradeDecision::NoTrade => "NO_TRADE",
        };
        let replay = replay_stored_decision(
            "BTCUSDT",
            42,
            stored,
            original.score,
            &reports,
            FusionPolicy::default(),
            false,
        );
        assert!(replay.matched, "{:?}", replay.differences);
        assert_eq!(replay.replayed_decision, original.decision);
    }

    #[test]
    fn replay_reports_policy_or_state_drift() {
        let reports = vec![
            bullish("structure"),
            bullish("hidden_state"),
            bullish("concept_smc"),
        ];
        let replay = replay_stored_decision(
            "BTCUSDT",
            42,
            "BUY",
            0.9,
            &reports,
            FusionPolicy::default(),
            true,
        );
        assert!(!replay.matched);
        assert_eq!(replay.replayed_decision, TradeDecision::NoTrade);
        assert!(replay.differences.iter().any(|d| d.contains("decision")));
    }
}
