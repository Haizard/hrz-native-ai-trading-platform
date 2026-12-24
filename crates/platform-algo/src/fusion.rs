//! Master fusion: slave reports -> decision.

use ensemble_intelligence::{fuse, Decision as EnsembleDecision, Evidence, RiskGate};

use crate::master::{MasterDecision, TradeDecision};
use crate::slave::{SlaveDirection, SlaveReport};

/// Fusion policy.
#[derive(Debug, Clone, Copy)]
pub struct FusionPolicy {
    /// Minimum ensemble confidence score to act.
    pub threshold: f64,
    /// Require at least this many voting sources.
    pub min_voting_sources: usize,
}

impl Default for FusionPolicy {
    fn default() -> Self {
        Self { threshold: 0.35, min_voting_sources: 3 }
    }
}

/// Fuse slave reports into a master decision.
#[must_use]
pub fn fuse_reports(symbol: &str, as_of_ns: i64, reports: &[SlaveReport], policy: FusionPolicy, kill_switch: bool) -> MasterDecision {
    let mut evidence: Vec<Evidence> = Vec::new();
    let mut ignored_sources = Vec::new();
    let mut used_sources = Vec::new();
    let mut disagreements = Vec::new();
    let mut veto_reasons = Vec::new();

    for report in reports {
        if report.veto {
            veto_reasons.push(format!("{}: veto", report.slave_id));
        }
        if !report.vote_eligible || report.direction == SlaveDirection::Unknown {
            ignored_sources.push(report.slave_id.clone());
            continue;
        }
        if report.evidence.is_empty() {
            // fallback evidence from report-level direction
            evidence.push(Evidence {
                source: report.slave_id.clone(),
                category: ensemble_intelligence::EvidenceCategory::Regime,
                direction: report.direction.to_ensemble(),
                strength: report.strength.clamp(0.0, 1.0),
                reliability: report.confidence.clamp(0.0, 1.0).max(0.1),
                valid: true,
                observed_at: as_of_ns,
                note: "report-level fallback".to_string(),
            });
            used_sources.push(report.slave_id.clone());
        } else {
            for e in &report.evidence {
                if e.valid {
                    evidence.push(e.clone());
                }
            }
            used_sources.push(report.slave_id.clone());
        }
    }

    let data_ok = reports.iter().any(|r| r.vote_eligible && r.direction != SlaveDirection::Unknown);
    let risk_ok = veto_reasons.is_empty();
    let gate = RiskGate { data_ok, risk_ok, kill_switch };
    let mut proposal = fuse(&evidence, gate, policy.threshold);

    // Quorum rule
    let voting_count = reports.iter().filter(|r| r.vote_eligible && r.direction != SlaveDirection::Unknown).count();
    if voting_count < policy.min_voting_sources && !kill_switch && data_ok && risk_ok {
        proposal.decision = EnsembleDecision::Wait;
        proposal.explanations.push(format!("insufficient voting quorum: {voting_count} < {}", policy.min_voting_sources));
    }

    // HTF/LTF agreement rule (simple): if HTF 4h/1h disagree with LTF 15m/5m, wait.
    let htf_bias = dominant_bias(reports, &["4h", "1h", "1d"]);
    let ltf_bias = dominant_bias(reports, &["15m", "5m"]);
    if let (Some(h), Some(l)) = (htf_bias, ltf_bias) {
        if h != SlaveDirection::Neutral && l != SlaveDirection::Neutral && h != l {
            disagreements.push(format!("HTF/LTF conflict: htf={h:?} ltf={l:?}"));
            if matches!(proposal.decision, EnsembleDecision::Buy | EnsembleDecision::Sell) {
                proposal.decision = EnsembleDecision::Wait;
                proposal.explanations.push("HTF/LTF conflict => WAIT".to_string());
            }
        }
    }

    disagreements.extend(proposal.disagreements.clone());
    disagreements.extend(veto_reasons);

    let decision = match proposal.decision {
        EnsembleDecision::Buy => TradeDecision::Buy,
        EnsembleDecision::Sell => TradeDecision::Sell,
        EnsembleDecision::Wait => TradeDecision::Wait,
        EnsembleDecision::NoTrade => TradeDecision::NoTrade,
    };

    MasterDecision {
        symbol: symbol.to_string(),
        as_of_ns,
        decision,
        score: proposal.score,
        confidence: proposal.confidence,
        used_sources: if used_sources.is_empty() { proposal.used_sources } else { used_sources },
        ignored_sources: {
            let mut all = ignored_sources;
            all.extend(proposal.ignored_sources);
            all.sort();
            all.dedup();
            all
        },
        disagreements,
        explanation: serde_json::json!({
            "ensemble": proposal.explanations,
            "threshold": policy.threshold,
            "voting_count": voting_count,
            "htf_bias": htf_bias.map(|d| format!("{d:?}")),
            "ltf_bias": ltf_bias.map(|d| format!("{d:?}")),
        }),
        slave_reports: reports.to_vec(),
    }
}

fn dominant_bias(reports: &[SlaveReport], tfs: &[&str]) -> Option<SlaveDirection> {
    let mut bull = 0.0f64;
    let mut bear = 0.0f64;
    for r in reports.iter().filter(|r| r.vote_eligible) {
        for f in &r.per_frame {
            if !tfs.iter().any(|tf| f.timeframe.eq_ignore_ascii_case(tf) || f.timeframe.contains(tf)) {
                continue;
            }
            match f.bias {
                SlaveDirection::Bullish => bull += f.strength.max(0.1),
                SlaveDirection::Bearish => bear += f.strength.max(0.1),
                _ => {}
            }
        }
    }
    if bull == 0.0 && bear == 0.0 { return None; }
    if bull > bear * 1.2 { Some(SlaveDirection::Bullish) }
    else if bear > bull * 1.2 { Some(SlaveDirection::Bearish) }
    else { Some(SlaveDirection::Neutral) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slave::SlaveReport;

    #[test]
    fn no_reports_means_no_trade_or_wait() {
        let d = fuse_reports("BTCUSDT", 0, &[], FusionPolicy::default(), false);
        assert!(matches!(d.decision, TradeDecision::NoTrade | TradeDecision::Wait));
    }

    #[test]
    fn kill_switch_blocks() {
        let r = SlaveReport::unavailable("structure", "BTCUSDT", 0, vec!["1h".into()], "x");
        let d = fuse_reports("BTCUSDT", 0, &[r], FusionPolicy::default(), true);
        assert_eq!(d.decision, TradeDecision::NoTrade);
    }
}
