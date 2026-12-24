//! Live-mode gating contracts for the platform algo bot.
//!
//! Live execution is fail-closed: every gate must pass before a real venue order
//! may be sent. Default behavior is paper/shadow only.

use serde::{Deserialize, Serialize};

/// Runtime live gate configuration (from environment/operator config).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveGateConfig {
    /// Global live feature flag. Must be true to consider any live sending.
    pub live_enabled: bool,
    /// Dry-run/shadow mode. When true, build/validate intents but never send.
    pub dry_run: bool,
    /// Required confirmation token value (must match arm confirmation).
    pub confirm_token: Option<String>,
    /// Max notional per order in quote currency.
    pub max_notional_usd: f64,
    /// Max live orders per run.
    pub max_orders_per_run: u32,
    /// Optional venue allowlist (uppercase). Empty means venue must still match bot venue.
    pub allowed_venues: Vec<String>,
}

impl Default for LiveGateConfig {
    fn default() -> Self {
        Self {
            live_enabled: false,
            dry_run: true,
            confirm_token: None,
            max_notional_usd: 0.0,
            max_orders_per_run: 0,
            allowed_venues: Vec::new(),
        }
    }
}

impl LiveGateConfig {
    /// Load live gate config from environment. Defaults are fail-closed.
    #[must_use]
    pub fn from_env() -> Self {
        let live_enabled = std::env::var("PLATFORM_ALGO_LIVE_ENABLED")
            .ok()
            .as_deref()
            == Some("true");
        let dry_run = std::env::var("PLATFORM_ALGO_LIVE_DRY_RUN")
            .ok()
            .map(|v| v != "false" && v != "0")
            .unwrap_or(true);
        let confirm_token = std::env::var("PLATFORM_ALGO_LIVE_CONFIRM_TOKEN")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let max_notional_usd = std::env::var("PLATFORM_ALGO_LIVE_MAX_NOTIONAL_USD")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0);
        let max_orders_per_run = std::env::var("PLATFORM_ALGO_LIVE_MAX_ORDERS_PER_RUN")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0);
        let allowed_venues = std::env::var("PLATFORM_ALGO_LIVE_VENUES")
            .ok()
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_ascii_uppercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            live_enabled,
            dry_run,
            confirm_token,
            max_notional_usd,
            max_orders_per_run,
            allowed_venues,
        }
    }
}

/// Persisted arm state for a bot (from DB).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveArmState {
    /// Bot id.
    pub bot_id: String,
    /// Whether the operator has armed live mode.
    pub armed: bool,
    /// Whether this arm is shadow/dry-run only.
    pub dry_run: bool,
    /// Optional expiry (unix ns).
    pub expires_at_ns: Option<i64>,
    /// Max notional per order (quote).
    pub max_notional_usd: f64,
    /// Max orders per run.
    pub max_orders_per_run: u32,
    /// Operator reason.
    pub reason: Option<String>,
}

impl LiveArmState {
    /// Returns true when the arm is active at `now_ns`.
    #[must_use]
    pub fn is_active(&self, now_ns: i64) -> bool {
        if !self.armed {
            return false;
        }
        match self.expires_at_ns {
            Some(exp) => now_ns <= exp,
            None => true,
        }
    }
}

/// Result of evaluating live gates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveGateDecision {
    /// Whether a real live order may be sent.
    pub allow_live_send: bool,
    /// Whether shadow/dry-run live intent may be recorded.
    pub allow_shadow: bool,
    /// Reasons/blockers (empty when fully allowed).
    pub reasons: Vec<String>,
}

/// Evaluate all live gates. Fail-closed.
#[must_use]
pub fn evaluate_live_gates(
    cfg: &LiveGateConfig,
    arm: Option<&LiveArmState>,
    bot_mode_live: bool,
    venue: &str,
    now_ns: i64,
    requested_notional_usd: f64,
    orders_sent_this_run: u32,
) -> LiveGateDecision {
    let mut reasons = Vec::new();
    if !bot_mode_live {
        reasons.push("bot mode is not live".to_string());
    }
    if !cfg.live_enabled {
        reasons.push("PLATFORM_ALGO_LIVE_ENABLED is not true".to_string());
    }
    let Some(arm) = arm else {
        reasons.push("live arm state missing".to_string());
        return LiveGateDecision {
            allow_live_send: false,
            allow_shadow: bot_mode_live,
            reasons,
        };
    };
    if !arm.is_active(now_ns) {
        reasons.push("live arm is not active".to_string());
    }
    if !cfg.allowed_venues.is_empty()
        && !cfg
            .allowed_venues
            .iter()
            .any(|v| v.eq_ignore_ascii_case(venue))
    {
        reasons.push(format!("venue {venue} not in PLATFORM_ALGO_LIVE_VENUES"));
    }
    let cap = if arm.max_notional_usd > 0.0 {
        arm.max_notional_usd
    } else {
        cfg.max_notional_usd
    };
    if cap <= 0.0 {
        reasons.push("live max notional cap is not configured".to_string());
    } else if requested_notional_usd > cap {
        reasons.push(format!(
            "order notional {:.2} exceeds live cap {:.2}",
            requested_notional_usd, cap
        ));
    }
    let max_orders = if arm.max_orders_per_run > 0 {
        arm.max_orders_per_run
    } else {
        cfg.max_orders_per_run
    };
    if max_orders == 0 {
        reasons.push("live max orders per run is not configured".to_string());
    } else if orders_sent_this_run >= max_orders {
        reasons.push("live max orders per run reached".to_string());
    }
    if cfg.confirm_token.is_none() {
        reasons.push("PLATFORM_ALGO_LIVE_CONFIRM_TOKEN is not configured".to_string());
    }

    let shadow_ok = bot_mode_live && arm.is_active(now_ns);
    let allow_live_send = reasons.is_empty() && !cfg.dry_run && !arm.dry_run;
    if cfg.dry_run {
        reasons.push("PLATFORM_ALGO_LIVE_DRY_RUN is enabled (shadow only)".to_string());
    } else if arm.dry_run {
        reasons.push("arm is dry-run/shadow only".to_string());
    }
    // allow_live_send was computed before dry-run reasons push; re-evaluate.
    let allow_live_send = allow_live_send && reasons.iter().all(|r| !r.contains("dry-run") && !r.contains("shadow only"));
    LiveGateDecision {
        allow_live_send,
        allow_shadow: shadow_ok,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> LiveGateConfig {
        LiveGateConfig {
            live_enabled: true,
            dry_run: false,
            confirm_token: Some("ok".into()),
            max_notional_usd: 100.0,
            max_orders_per_run: 2,
            allowed_venues: vec!["BINANCE".into()],
        }
    }

    fn arm() -> LiveArmState {
        LiveArmState {
            bot_id: "b".into(),
            armed: true,
            dry_run: false,
            expires_at_ns: None,
            max_notional_usd: 100.0,
            max_orders_per_run: 2,
            reason: None,
        }
    }

    #[test]
    fn gates_fail_closed_by_default() {
        let d = evaluate_live_gates(&LiveGateConfig::default(), None, true, "binance", 0, 50.0, 0);
        assert!(!d.allow_live_send);
        assert!(!d.reasons.is_empty());
    }

    #[test]
    fn armed_non_dry_run_passes() {
        let d = evaluate_live_gates(&cfg(), Some(&arm()), true, "binance", 0, 50.0, 0);
        assert!(d.allow_live_send, "{:?}", d.reasons);
    }

    #[test]
    fn dry_run_blocks_send_but_allows_shadow() {
        let mut c = cfg();
        c.dry_run = true;
        let d = evaluate_live_gates(&c, Some(&arm()), true, "binance", 0, 50.0, 0);
        assert!(!d.allow_live_send);
        assert!(d.allow_shadow);
    }

    #[test]
    fn notional_cap_blocks() {
        let d = evaluate_live_gates(&cfg(), Some(&arm()), true, "binance", 0, 150.0, 0);
        assert!(!d.allow_live_send);
        assert!(d.reasons.iter().any(|r| r.contains("notional")));
    }
}
