//! Slave report contracts.
//!
//! A slave is a deterministic top-down analyzer. It reads a shared
//! `MultiTimeframeObservation` and returns a normalized report. Slaves never
//! place orders.

use serde::{Deserialize, Serialize};

/// Direction/bias reported by a slave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlaveDirection {
    /// Bullish bias.
    Bullish,
    /// Bearish bias.
    Bearish,
    /// Neutral/no directional bias.
    Neutral,
    /// Unknown/unavailable (missing data, error, timeout).
    Unknown,
}

impl SlaveDirection {
    /// Convert to ensemble direction for voting slaves.
    pub fn to_ensemble(self) -> ensemble_intelligence::Direction {
        match self {
            Self::Bullish => ensemble_intelligence::Direction::Bullish,
            Self::Bearish => ensemble_intelligence::Direction::Bearish,
            Self::Neutral | Self::Unknown => ensemble_intelligence::Direction::Neutral,
        }
    }
}

/// One timeframe's finding inside a top-down slave report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameFinding {
    /// Timeframe name (e.g. "4h").
    pub timeframe: String,
    /// Bias for this frame.
    pub bias: SlaveDirection,
    /// Evidence strength 0..1 (not probability).
    pub strength: f64,
    /// Human-auditable notes.
    pub notes: Vec<String>,
    /// Optional structured metrics from the analyzer.
    #[serde(default)]
    pub metrics: serde_json::Value,
}

/// Normalized report emitted by one slave for one symbol/run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlaveReport {
    /// Stable slave id.
    pub slave_id: String,
    /// Symbol analyzed.
    pub symbol: String,
    /// Observation timestamp (unix ns).
    pub as_of_ns: i64,
    /// Ladder used, coarsest -> finest.
    pub ladder: Vec<String>,
    /// Final top-down direction.
    pub direction: SlaveDirection,
    /// Final evidence strength 0..1 (not probability).
    pub strength: f64,
    /// Confidence/quality 0..1 (data/support quality, not win probability).
    pub confidence: f64,
    /// Whether this slave may vote in master fusion.
    pub vote_eligible: bool,
    /// Hard veto (risk/toxicity/invalid data policy).
    pub veto: bool,
    /// Per-frame findings (top-down order).
    pub per_frame: Vec<FrameFinding>,
    /// Cross-frame relations (alignment/conflict/dependency/volatility transmission).
    #[serde(default)]
    pub cross_frame: serde_json::Value,
    /// Optional setup candidate (entry/stop/targets/invalidation).
    #[serde(default)]
    pub setup: Option<serde_json::Value>,
    /// Data quality summary.
    #[serde(default)]
    pub data_quality: serde_json::Value,
    /// Limitations/caveats.
    #[serde(default)]
    pub limitations: Vec<String>,
    /// Normalized ensemble evidence items produced by this slave.
    #[serde(default)]
    pub evidence: Vec<ensemble_intelligence::Evidence>,
}

impl SlaveReport {
    /// Convenience: report an unavailable slave.
    pub fn unavailable(slave_id: impl Into<String>, symbol: impl Into<String>, as_of_ns: i64, ladder: Vec<String>, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            slave_id: slave_id.into(),
            symbol: symbol.into(),
            as_of_ns,
            ladder,
            direction: SlaveDirection::Unknown,
            strength: 0.0,
            confidence: 0.0,
            vote_eligible: false,
            veto: false,
            per_frame: Vec::new(),
            cross_frame: serde_json::Value::Null,
            setup: None,
            data_quality: serde_json::json!({"ok": false, "reason": reason}),
            limitations: vec!["slave unavailable".to_string()],
            evidence: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_report_is_not_voting() {
        let r = SlaveReport::unavailable("structure", "BTCUSDT", 0, vec!["1h".into()], "timeout");
        assert_eq!(r.direction, SlaveDirection::Unknown);
        assert!(!r.vote_eligible);
        assert!(!r.veto);
        assert_eq!(r.evidence.len(), 0);
    }
}
