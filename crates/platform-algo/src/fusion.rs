//! Master fusion: slave reports -> decision.
//!
//! Base scoring uses `ensemble_intelligence::fuse()`. Hard platform rules are
//! applied around it, in fail-closed order:
//!
//! 1. kill switch / any slave veto / unusable data => `NO_TRADE`;
//! 2. insufficient total or per-category voting quorum => `WAIT`;
//! 3. higher-timeframe vs lower-timeframe conflict => `WAIT`;
//! 4. no explicit lower-timeframe trigger in the proposed direction => `WAIT`.
//!
//! Every downgrade is recorded in `disagreements` / `explanation` so an
//! operator can see exactly why the bot stood down.

use ensemble_intelligence::{fuse, Decision as EnsembleDecision, Evidence, RiskGate};
use serde::{Deserialize, Serialize};

use crate::master::{MasterDecision, TradeDecision};
use crate::slave::{SlaveDirection, SlaveReport};

/// Per-slave-category weight multipliers applied to evidence strength before
/// ensemble fusion. Weights are clamped to `[0, 2]` at use time.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CategoryWeights {
    /// Model/discipline slaves (structure, volatility, Markov, ...).
    pub model: f64,
    /// Concept-family slaves (`concept_*`).
    pub concept: f64,
    /// Setup/scanner slaves (`scanner_*`).
    pub setup: f64,
    /// Real-tick microstructure/order-flow slaves.
    pub orderflow: f64,
}

impl Default for CategoryWeights {
    fn default() -> Self {
        Self {
            model: 1.0,
            concept: 0.9,
            setup: 0.8,
            orderflow: 1.1,
        }
    }
}

impl CategoryWeights {
    fn for_category(self, category: SlaveCategory) -> f64 {
        let w = match category {
            SlaveCategory::Model => self.model,
            SlaveCategory::Concept => self.concept,
            SlaveCategory::Setup => self.setup,
            SlaveCategory::Orderflow => self.orderflow,
            SlaveCategory::Context => 0.0,
        };
        w.clamp(0.0, 2.0)
    }
}

/// Minimum number of voting slaves required per category (in addition to the
/// total quorum).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CategoryQuorum {
    /// Minimum voting model slaves.
    pub model: usize,
    /// Minimum voting concept slaves.
    pub concept: usize,
    /// Minimum voting order-flow slaves.
    pub orderflow: usize,
}

impl Default for CategoryQuorum {
    fn default() -> Self {
        Self {
            model: 1,
            concept: 0,
            orderflow: 0,
        }
    }
}

/// Coarse slave category used for weighting and category quorum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlaveCategory {
    /// Model / discipline slaves.
    Model,
    /// Concept-family slaves.
    Concept,
    /// Setup/scanner slaves.
    Setup,
    /// Order-flow / microstructure slaves.
    Orderflow,
    /// Context-only slaves (never vote).
    Context,
}

/// Classify a slave id into its fusion category.
#[must_use]
pub fn slave_category(slave_id: &str) -> SlaveCategory {
    if slave_id.starts_with("concept_") {
        SlaveCategory::Concept
    } else if slave_id.starts_with("orderflow_") || slave_id.starts_with("liquidity_") {
        SlaveCategory::Orderflow
    } else if slave_id.starts_with("scanner_") || matches!(slave_id, "alchemist_msnr" | "apa_trading_physiology" | "flipping_markets") {
        SlaveCategory::Setup
    } else if slave_id == "research_lab" {
        SlaveCategory::Context
    } else {
        SlaveCategory::Model
    }
}

/// Fusion policy.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FusionPolicy {
    /// Minimum ensemble confidence score to act.
    pub threshold: f64,
    /// Require at least this many voting sources.
    pub min_voting_sources: usize,
    /// Category weights for evidence strength.
    pub weights: CategoryWeights,
    /// Per-category minimum voting counts.
    pub quorum: CategoryQuorum,
    /// Require a lower-timeframe finding in the proposed direction.
    pub require_ltf_trigger: bool,
    /// Minimum per-frame strength for an LTF finding to count as a trigger.
    pub min_ltf_trigger_strength: f64,
}

impl Default for FusionPolicy {
    fn default() -> Self {
        Self {
            threshold: 0.35,
            min_voting_sources: 3,
            weights: CategoryWeights::default(),
            quorum: CategoryQuorum::default(),
            require_ltf_trigger: true,
            min_ltf_trigger_strength: 0.15,
        }
    }
}

fn is_htf(timeframe: &str) -> bool {
    let tf = timeframe.to_ascii_lowercase();
    tf == "1d" || tf == "3d" || tf == "1w" || tf == "4h" || tf == "6h" || tf == "8h" || tf == "12h" || tf == "1h"
}

fn is_ltf(timeframe: &str) -> bool {
    let tf = timeframe.to_ascii_lowercase();
    tf == "15m" || tf == "5m" || tf == "3m" || tf == "1m"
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
        let category = slave_category(&report.slave_id);
        if !report.vote_eligible
            || report.direction == SlaveDirection::Unknown
            || category == SlaveCategory::Context
        {
            ignored_sources.push(report.slave_id.clone());
            continue;
        }
        let weight = policy.weights.for_category(category);
        let mut contributed = false;
        if report.evidence.is_empty() {
            // Fallback evidence from report-level direction.
            let strength = (report.strength.clamp(0.0, 1.0) * weight).clamp(0.0, 1.0);
            evidence.push(Evidence {
                source: report.slave_id.clone(),
                category: ensemble_intelligence::EvidenceCategory::Regime,
                direction: report.direction.to_ensemble(),
                strength,
                reliability: report.confidence.clamp(0.0, 1.0).max(0.1),
                valid: true,
                observed_at: as_of_ns,
                note: "report-level fallback".to_string(),
            });
            contributed = true;
        } else {
            for e in &report.evidence {
                if e.valid {
                    let mut weighted = e.clone();
                    weighted.strength = (weighted.strength.clamp(0.0, 1.0) * weight).clamp(0.0, 1.0);
                    evidence.push(weighted);
                    contributed = true;
                }
            }
        }
        if contributed {
            used_sources.push(report.slave_id.clone());
        } else {
            ignored_sources.push(report.slave_id.clone());
        }
    }

    let voting_reports: Vec<&SlaveReport> = reports
        .iter()
        .filter(|r| {
            r.vote_eligible
                && r.direction != SlaveDirection::Unknown
                && slave_category(&r.slave_id) != SlaveCategory::Context
        })
        .collect();
    let voting_count = voting_reports.len();
    let data_ok = voting_count > 0;
    let risk_ok = veto_reasons.is_empty();
    let gate = RiskGate {
        data_ok,
        risk_ok,
        kill_switch,
    };
    let mut proposal = fuse(&evidence, gate, policy.threshold);

    // 1. Hard risk gates.
    if kill_switch {
        proposal.decision = EnsembleDecision::NoTrade;
        proposal.explanations.push("kill switch active => NO_TRADE".to_string());
    }
    if !veto_reasons.is_empty() {
        proposal.decision = EnsembleDecision::NoTrade;
        proposal
            .explanations
            .push(format!("slave veto ({}): => NO_TRADE", veto_reasons.join("; ")));
    }
    if !data_ok && matches!(proposal.decision, EnsembleDecision::Buy | EnsembleDecision::Sell) {
        proposal.decision = EnsembleDecision::NoTrade;
        proposal
            .explanations
            .push("no usable voting data => NO_TRADE".to_string());
    }

    // 2. Total quorum.
    if voting_count < policy.min_voting_sources {
        if matches!(proposal.decision, EnsembleDecision::Buy | EnsembleDecision::Sell) {
            proposal.decision = EnsembleDecision::Wait;
        }
        proposal.explanations.push(format!(
            "insufficient voting quorum: {voting_count} < {}",
            policy.min_voting_sources
        ));
    }

    // 3. Category quorum.
    let model_count = voting_reports
        .iter()
        .filter(|r| slave_category(&r.slave_id) == SlaveCategory::Model)
        .count();
    let concept_count = voting_reports
        .iter()
        .filter(|r| slave_category(&r.slave_id) == SlaveCategory::Concept)
        .count();
    let orderflow_count = voting_reports
        .iter()
        .filter(|r| slave_category(&r.slave_id) == SlaveCategory::Orderflow)
        .count();
    let category_quorum_ok = model_count >= policy.quorum.model
        && concept_count >= policy.quorum.concept
        && orderflow_count >= policy.quorum.orderflow;
    if !category_quorum_ok {
        if matches!(proposal.decision, EnsembleDecision::Buy | EnsembleDecision::Sell) {
            proposal.decision = EnsembleDecision::Wait;
        }
        proposal.explanations.push(format!(
            "category quorum not met: model={model_count}/{} concept={concept_count}/{} orderflow={orderflow_count}/{}",
            policy.quorum.model, policy.quorum.concept, policy.quorum.orderflow
        ));
    }

    // 4. HTF/LTF agreement: disagreement between coarse and fine bias => WAIT.
    let htf_bias = dominant_bias(&voting_reports, is_htf);
    let ltf_bias = dominant_bias(&voting_reports, is_ltf);
    if let (Some(h), Some(l)) = (htf_bias, ltf_bias) {
        if h != SlaveDirection::Neutral && l != SlaveDirection::Neutral && h != l {
            disagreements.push(format!("HTF/LTF conflict: htf={h:?} ltf={l:?}"));
            if matches!(proposal.decision, EnsembleDecision::Buy | EnsembleDecision::Sell) {
                proposal.decision = EnsembleDecision::Wait;
                proposal
                    .explanations
                    .push("HTF/LTF conflict => WAIT".to_string());
            }
        }
    }

    // 5. Explicit LTF trigger in the proposed direction.
    let mut ltf_trigger = false;
    if matches!(proposal.decision, EnsembleDecision::Buy | EnsembleDecision::Sell) {
        let wanted = if matches!(proposal.decision, EnsembleDecision::Buy) {
            SlaveDirection::Bullish
        } else {
            SlaveDirection::Bearish
        };
        ltf_trigger = has_ltf_trigger(&voting_reports, wanted, policy.min_ltf_trigger_strength);
        if policy.require_ltf_trigger && !ltf_trigger {
            proposal.decision = EnsembleDecision::Wait;
            disagreements.push(format!(
                "no LTF trigger for {wanted:?} (need >= {:.2})",
                policy.min_ltf_trigger_strength
            ));
            proposal
                .explanations
                .push("no lower-timeframe trigger => WAIT".to_string());
        }
    }

    disagreements.extend(proposal.disagreements.clone());
    disagreements.extend(veto_reasons.clone());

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
        used_sources: if used_sources.is_empty() {
            proposal.used_sources
        } else {
            used_sources
        },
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
            "category_counts": {
                "model": model_count,
                "concept": concept_count,
                "orderflow": orderflow_count,
            },
            "category_quorum_ok": category_quorum_ok,
            "weights": {
                "model": policy.weights.model,
                "concept": policy.weights.concept,
                "setup": policy.weights.setup,
                "orderflow": policy.weights.orderflow,
            },
            "require_ltf_trigger": policy.require_ltf_trigger,
            "ltf_trigger": ltf_trigger,
            "htf_bias": htf_bias.map(|d| format!("{d:?}")),
            "ltf_bias": ltf_bias.map(|d| format!("{d:?}")),
            "veto_reasons": veto_reasons,
            "kill_switch": kill_switch,
        }),
        slave_reports: reports.to_vec(),
    }
}

fn dominant_bias<'a>(
    reports: &[&'a SlaveReport],
    matcher: impl Fn(&str) -> bool,
) -> Option<SlaveDirection> {
    let mut bull = 0.0f64;
    let mut bear = 0.0f64;
    for r in reports {
        for f in &r.per_frame {
            if !matcher(&f.timeframe) {
                continue;
            }
            match f.bias {
                SlaveDirection::Bullish => bull += f.strength.clamp(0.0, 1.0).max(0.1),
                SlaveDirection::Bearish => bear += f.strength.clamp(0.0, 1.0).max(0.1),
                _ => {}
            }
        }
    }
    if bull == 0.0 && bear == 0.0 {
        return None;
    }
    if bull > bear * 1.2 {
        Some(SlaveDirection::Bullish)
    } else if bear > bull * 1.2 {
        Some(SlaveDirection::Bearish)
    } else {
        Some(SlaveDirection::Neutral)
    }
}

fn has_ltf_trigger(
    reports: &[&SlaveReport],
    direction: SlaveDirection,
    min_strength: f64,
) -> bool {
    reports.iter().any(|r| {
        let frame_trigger = r.per_frame.iter().any(|f| {
            is_ltf(&f.timeframe) && f.bias == direction && f.strength >= min_strength
        });
        if frame_trigger {
            return true;
        }
        // Fallback for a report with no per-frame detail: its own report-level
        // direction counts as the finest available statement.
        r.per_frame.is_empty() && r.direction == direction && r.strength >= min_strength
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slave::{FrameFinding, SlaveReport};

    fn frame(tf: &str, bias: SlaveDirection, strength: f64) -> FrameFinding {
        FrameFinding {
            timeframe: tf.to_string(),
            bias,
            strength,
            notes: Vec::new(),
            metrics: serde_json::Value::Null,
        }
    }

    fn report(id: &str, bias: SlaveDirection, strength: f64, frames: Vec<FrameFinding>) -> SlaveReport {
        SlaveReport {
            slave_id: id.to_string(),
            symbol: "BTCUSDT".to_string(),
            as_of_ns: 0,
            ladder: vec!["4h".into(), "1h".into(), "15m".into(), "5m".into()],
            direction: bias,
            strength,
            confidence: 0.8,
            vote_eligible: true,
            veto: false,
            per_frame: frames,
            cross_frame: serde_json::Value::Null,
            setup: None,
            data_quality: serde_json::json!({"ok": true}),
            limitations: Vec::new(),
            evidence: Vec::new(),
        }
    }

    fn bullish_aligned(id: &str) -> SlaveReport {
        report(
            id,
            SlaveDirection::Bullish,
            0.8,
            vec![
                frame("4h", SlaveDirection::Bullish, 0.8),
                frame("1h", SlaveDirection::Bullish, 0.8),
                frame("15m", SlaveDirection::Bullish, 0.7),
                frame("5m", SlaveDirection::Bullish, 0.7),
            ],
        )
    }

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

    #[test]
    fn aligned_bullish_reports_produce_buy() {
        let reports = vec![
            bullish_aligned("structure"),
            bullish_aligned("hidden_state"),
            bullish_aligned("concept_smc"),
        ];
        let d = fuse_reports("BTCUSDT", 0, &reports, FusionPolicy::default(), false);
        assert_eq!(d.decision, TradeDecision::Buy, "{:?}", d.explanation);
        assert_eq!(d.explanation["ltf_trigger"], true);
        assert_eq!(d.explanation["category_quorum_ok"], true);
    }

    #[test]
    fn veto_forces_no_trade_even_when_evidence_is_bullish() {
        let mut veto = bullish_aligned("orderflow_vpin");
        veto.veto = true;
        let reports = vec![bullish_aligned("structure"), bullish_aligned("concept_smc"), veto];
        let d = fuse_reports("BTCUSDT", 0, &reports, FusionPolicy::default(), false);
        assert_eq!(d.decision, TradeDecision::NoTrade);
        assert!(d.disagreements.iter().any(|s| s.contains("veto")));
    }

    #[test]
    fn insufficient_total_quorum_waits() {
        let reports = vec![bullish_aligned("structure"), bullish_aligned("hidden_state")];
        let d = fuse_reports("BTCUSDT", 0, &reports, FusionPolicy::default(), false);
        assert_eq!(d.decision, TradeDecision::Wait, "{:?}", d.explanation);
        assert!(d
            .explanation["ensemble"]
            .to_string()
            .contains("insufficient voting quorum"));
    }

    #[test]
    fn missing_data_quorum_waits_without_fake_neutral() {
        let unavailable = SlaveReport::unavailable(
            "structure",
            "BTCUSDT",
            0,
            vec!["4h".into()],
            "no candles",
        );
        let reports = vec![unavailable.clone(), unavailable];
        let d = fuse_reports("BTCUSDT", 0, &reports, FusionPolicy::default(), false);
        assert!(matches!(d.decision, TradeDecision::Wait | TradeDecision::NoTrade));
        assert!(d.used_sources.is_empty());
    }

    #[test]
    fn htf_bullish_ltf_bearish_waits() {
        let reports = vec![
            report(
                "structure",
                SlaveDirection::Bullish,
                0.8,
                vec![
                    frame("4h", SlaveDirection::Bullish, 0.9),
                    frame("1h", SlaveDirection::Bullish, 0.9),
                    frame("5m", SlaveDirection::Bearish, 0.7),
                ],
            ),
            report(
                "hidden_state",
                SlaveDirection::Bullish,
                0.8,
                vec![
                    frame("4h", SlaveDirection::Bullish, 0.8),
                    frame("5m", SlaveDirection::Bearish, 0.6),
                ],
            ),
            report(
                "concept_smc",
                SlaveDirection::Bearish,
                0.8,
                vec![
                    frame("4h", SlaveDirection::Bullish, 0.4),
                    frame("5m", SlaveDirection::Bearish, 0.8),
                ],
            ),
        ];
        let d = fuse_reports("BTCUSDT", 0, &reports, FusionPolicy::default(), false);
        assert_eq!(d.decision, TradeDecision::Wait, "{:?}", d.explanation);
        assert!(d.disagreements.iter().any(|s| s.contains("HTF/LTF conflict")));
    }

    #[test]
    fn missing_ltf_trigger_waits() {
        let htf_only = |id: &str| {
            report(
                id,
                SlaveDirection::Bullish,
                0.8,
                vec![
                    frame("4h", SlaveDirection::Bullish, 0.9),
                    frame("1h", SlaveDirection::Bullish, 0.9),
                ],
            )
        };
        let reports = vec![
            htf_only("structure"),
            htf_only("hidden_state"),
            htf_only("concept_smc"),
        ];
        let d = fuse_reports("BTCUSDT", 0, &reports, FusionPolicy::default(), false);
        assert_eq!(d.decision, TradeDecision::Wait, "{:?}", d.explanation);
        assert_eq!(d.explanation["ltf_trigger"], false);
    }

    #[test]
    fn category_quorum_blocks_concept_only_agreement() {
        let reports = vec![
            bullish_aligned("concept_smc"),
            bullish_aligned("concept_price_action"),
            bullish_aligned("concept_volume"),
        ];
        let d = fuse_reports("BTCUSDT", 0, &reports, FusionPolicy::default(), false);
        assert_eq!(d.decision, TradeDecision::Wait, "{:?}", d.explanation);
        assert_eq!(d.explanation["category_quorum_ok"], false);

        // With model quorum disabled the same evidence is actionable.
        let mut policy = FusionPolicy::default();
        policy.quorum.model = 0;
        let d = fuse_reports("BTCUSDT", 0, &reports, policy, false);
        assert_eq!(d.decision, TradeDecision::Buy, "{:?}", d.explanation);
    }

    #[test]
    fn category_weights_shift_score_and_are_exposed_in_audit() {
        let reports = vec![
            bullish_aligned("structure"),
            bullish_aligned("hidden_state"),
            bullish_aligned("concept_smc"),
        ];
        let base = fuse_reports("BTCUSDT", 0, &reports, FusionPolicy::default(), false);
        let mut policy = FusionPolicy::default();
        policy.weights.concept = 0.1;
        policy.weights.model = 2.0;
        let weighted = fuse_reports("BTCUSDT", 0, &reports, policy, false);
        assert_ne!(base.score, weighted.score);
        assert_eq!(weighted.explanation["weights"]["model"], 2.0);
    }

    #[test]
    fn context_slaves_never_vote() {
        let mut research = bullish_aligned("research_lab");
        research.vote_eligible = true; // even if misconfigured, category must ignore it
        let d = fuse_reports(
            "BTCUSDT",
            0,
            &[bullish_aligned("structure"), research],
            FusionPolicy::default(),
            false,
        );
        assert!(d.ignored_sources.iter().any(|s| s == "research_lab"));
        assert_eq!(d.explanation["voting_count"], 1);
    }
}
