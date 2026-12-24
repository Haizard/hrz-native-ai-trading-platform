//! Prometheus metrics for the platform algo bot.
//!
//! All writes go through [`observability::metrics::Registry`], which the
//! gateway serves at `/metrics` and the alert task evaluates. Metric names are
//! the shared constants from `observability::metrics`; this module owns the
//! label mapping and the primary-reason classification so dashboards,
//! alerts and the audit summary agree.

use std::collections::HashMap;

use observability::metrics::{
    Labels, Registry, PLATFORM_ALGO_DAILY_LOSS_BREACH, PLATFORM_ALGO_DECISION_REASONS,
    PLATFORM_ALGO_DECISIONS, PLATFORM_ALGO_DRAWDOWN_PCT, PLATFORM_ALGO_EQUITY,
    PLATFORM_ALGO_EXECUTION_FAILURES, PLATFORM_ALGO_KILL_SWITCH, PLATFORM_ALGO_LAST_RUN_TIMESTAMP,
    PLATFORM_ALGO_OPEN_POSITIONS, PLATFORM_ALGO_ORDERS_FILLED, PLATFORM_ALGO_ORDER_REJECTS,
    PLATFORM_ALGO_REALIZED_PNL, PLATFORM_ALGO_RUN_DURATION, PLATFORM_ALGO_RUN_ERRORS,
    PLATFORM_ALGO_RUNS, PLATFORM_ALGO_SLAVE_DURATION, PLATFORM_ALGO_SLAVE_FAILURES,
    PLATFORM_ALGO_SLAVE_VETOES, PLATFORM_ALGO_SYMBOLS_SCANNED,
};

use crate::executor::{ExecutionOutcome, ExecutionStatus};
use crate::master::{MasterDecision, TradeDecision};
use crate::portfolio::Portfolio;
use crate::slave::{SlaveDirection, SlaveReport};

/// Stable lowercase label for a master decision.
#[must_use]
pub fn decision_label(decision: TradeDecision) -> &'static str {
    match decision {
        TradeDecision::Buy => "buy",
        TradeDecision::Sell => "sell",
        TradeDecision::Wait => "wait",
        TradeDecision::NoTrade => "no_trade",
    }
}

/// Stable lowercase label for a stored decision string
/// (`BUY` | `SELL` | `WAIT` | `NO_TRADE`).
#[must_use]
pub fn decision_label_from_str(decision: &str) -> &'static str {
    match decision.trim().to_ascii_uppercase().as_str() {
        "BUY" => "buy",
        "SELL" => "sell",
        "WAIT" => "wait",
        _ => "no_trade",
    }
}

/// Primary reason code for a decision, derived from its audit explanation.
///
/// One reason per decision keeps label cardinality bounded. The audit payload
/// still carries every individual explanation/disagreement; this is only the
/// dashboard/alert bucket.
#[must_use]
pub fn reason_code(
    decision: &str,
    explanation: &serde_json::Value,
    disagreements: &serde_json::Value,
) -> &'static str {
    match decision.trim().to_ascii_uppercase().as_str() {
        "BUY" | "SELL" => return "signal",
        _ => {}
    }
    if explanation.get("kill_switch").and_then(serde_json::Value::as_bool) == Some(true) {
        return "kill_switch";
    }
    if explanation
        .get("veto_reasons")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        return "veto";
    }
    let ensemble = explanation
        .get("ensemble")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .unwrap_or_default();
    let disagreement_text = disagreements
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .unwrap_or_default();
    if ensemble.contains("insufficient voting quorum") {
        return "quorum";
    }
    if ensemble.contains("category quorum not met") {
        return "category_quorum";
    }
    if disagreement_text.contains("HTF/LTF conflict") || ensemble.contains("HTF/LTF conflict") {
        return "htf_ltf_conflict";
    }
    if ensemble.contains("no lower-timeframe trigger") {
        return "missing_ltf_trigger";
    }
    if explanation
        .get("voting_count")
        .and_then(serde_json::Value::as_u64)
        == Some(0)
        || ensemble.contains("no usable voting data")
    {
        return "no_data";
    }
    match decision.trim().to_ascii_uppercase().as_str() {
        "WAIT" => "wait",
        _ => "no_trade",
    }
}

/// Record one master decision: total count by decision and by primary reason.
pub fn record_decision(registry: &Registry, decision: &MasterDecision) {
    let label = decision_label(decision.decision);
    let decision_labels = Labels::new(&[("decision", label)]);
    registry.count(
        PLATFORM_ALGO_DECISIONS,
        "Platform algo master decisions by decision",
        &decision_labels,
    );
    let reason = reason_code(label, &decision.explanation, &serde_json::json!(decision.disagreements));
    let reason_labels = Labels::new(&[("decision", label), ("reason", reason)]);
    registry.count(
        PLATFORM_ALGO_DECISION_REASONS,
        "Platform algo master decisions by primary reason",
        &reason_labels,
    );
}

/// Record one slave report's latency, availability and veto state.
pub fn record_slave(registry: &Registry, slave_id: &str, duration_secs: f64, report: &SlaveReport) {
    let labels = Labels::new(&[("slave_id", slave_id)]);
    registry.observe(
        PLATFORM_ALGO_SLAVE_DURATION,
        "Platform algo slave analysis latency in seconds",
        &labels,
        duration_secs,
    );
    if report.direction == SlaveDirection::Unknown {
        registry.count(
            PLATFORM_ALGO_SLAVE_FAILURES,
            "Platform algo slave reports unavailable (missing data or panic)",
            &labels,
        );
    }
    if report.veto {
        registry.count(
            PLATFORM_ALGO_SLAVE_VETOES,
            "Platform algo slave hard vetoes",
            &labels,
        );
    }
}

/// Record a completed platform run (status must be `ok` or `error`).
pub fn record_run(
    registry: &Registry,
    status: &str,
    duration_secs: f64,
    symbols_scanned: usize,
) {
    let status = if status == "ok" { "ok" } else { "error" };
    registry.count(
        PLATFORM_ALGO_RUNS,
        "Platform algo runs by final status",
        &Labels::new(&[("status", status)]),
    );
    registry.observe(
        PLATFORM_ALGO_RUN_DURATION,
        "Platform algo run duration in seconds",
        &Labels::none(),
        duration_secs,
    );
    registry.inc_counter(
        PLATFORM_ALGO_SYMBOLS_SCANNED,
        "Symbols scanned by platform algo runs",
        &Labels::none(),
        symbols_scanned as u64,
    );
}

/// Record a per-symbol stage error (load, slave persist, decision persist,
/// execution persist, run finish, ...).
pub fn record_run_error(registry: &Registry, stage: &str) {
    registry.count(
        PLATFORM_ALGO_RUN_ERRORS,
        "Platform algo per-symbol pipeline errors by stage",
        &Labels::new(&[("stage", stage)]),
    );
}

/// Record an execution/persistence failure that should page an operator.
pub fn record_execution_failure(registry: &Registry, stage: &str) {
    registry.count(
        PLATFORM_ALGO_EXECUTION_FAILURES,
        "Platform algo execution and persistence failures by stage",
        &Labels::new(&[("stage", stage)]),
    );
}

/// Map an executor block reason onto a bounded label value.
#[must_use]
pub fn block_reason_code(reason: &str) -> &'static str {
    let reason = reason.to_ascii_lowercase();
    if reason.contains("kill switch") {
        "kill_switch"
    } else if reason.contains("not active") {
        "not_active"
    } else if reason.contains("cooldown") {
        "cooldown"
    } else if reason.contains("max open positions") {
        "max_open_positions"
    } else if reason.contains("daily loss") {
        "daily_loss"
    } else if reason.contains("capital") {
        "capital"
    } else if reason.contains("max position percent") {
        "max_position_percent"
    } else if reason.contains("price bar") {
        "invalid_bar"
    } else if reason.contains("live mode") {
        "live_mode_disabled"
    } else if reason.contains("position") {
        "position_limit"
    } else {
        "blocked"
    }
}

/// Record paper execution outcomes: filled orders and blocked intents.
pub fn record_execution(registry: &Registry, outcome: &ExecutionOutcome) {
    for order in &outcome.orders {
        registry.count(
            PLATFORM_ALGO_ORDERS_FILLED,
            "Platform algo orders emitted/filled by action",
            &Labels::new(&[("action", order.action.as_str())]),
        );
    }
    if outcome.status == ExecutionStatus::Blocked {
        let code = block_reason_code(&outcome.reason);
        registry.count(
            PLATFORM_ALGO_ORDER_REJECTS,
            "Platform algo order intents blocked or rejected by reason",
            &Labels::new(&[("reason", code)]),
        );
    }
}

/// Record a bot's kill-switch gauge (1 engaged, 0 clear).
pub fn record_kill_switch(registry: &Registry, bot_id: &str, enabled: bool) {
    let labels = Labels::new(&[("bot_id", bot_id)]);
    registry.set_gauge(
        PLATFORM_ALGO_KILL_SWITCH,
        "Platform algo bot kill switch state (1 engaged, 0 clear)",
        &labels,
        if enabled { 1.0 } else { 0.0 },
    );
}

/// Record the timestamp of the latest completed run for a bot.
pub fn record_run_timestamp(registry: &Registry, bot_id: &str, now_ns: i64) {
    let labels = Labels::new(&[("bot_id", bot_id)]);
    registry.set_gauge(
        PLATFORM_ALGO_LAST_RUN_TIMESTAMP,
        "Unix seconds of the most recent completed platform algo run per bot",
        &labels,
        now_ns as f64 / 1_000_000_000.0,
    );
}

/// Publish PnL, equity, drawdown, open-position, daily-loss-breach and
/// kill-switch gauges for one bot from its reconstructed portfolio.
pub fn record_portfolio(
    registry: &Registry,
    bot_id: &str,
    capital: f64,
    max_daily_loss_pct: f64,
    kill_switch: bool,
    now_ns: i64,
    portfolio: &Portfolio,
    last_prices: &HashMap<String, f64>,
) {
    let labels = Labels::new(&[("bot_id", bot_id)]);
    let equity = portfolio.equity(last_prices);
    let realized = portfolio.realized_pnl();
    let realized_today = portfolio.realized_pnl_today(now_ns);
    let open_positions = portfolio.open_count();
    registry.set_gauge(
        PLATFORM_ALGO_REALIZED_PNL,
        "Platform algo realized PnL in quote currency",
        &labels,
        realized,
    );
    registry.set_gauge(
        PLATFORM_ALGO_EQUITY,
        "Platform algo mark-to-market equity in quote currency",
        &labels,
        equity,
    );
    let drawdown_pct = if capital > 0.0 && equity.is_finite() {
        ((capital - equity) / capital * 100.0).max(0.0)
    } else {
        0.0
    };
    registry.set_gauge(
        PLATFORM_ALGO_DRAWDOWN_PCT,
        "Platform algo drawdown from configured capital in percent",
        &labels,
        drawdown_pct,
    );
    registry.set_gauge(
        PLATFORM_ALGO_OPEN_POSITIONS,
        "Platform algo open positions",
        &labels,
        open_positions as f64,
    );
    let daily_breach = max_daily_loss_pct > 0.0
        && equity.is_finite()
        && equity > 0.0
        && realized_today <= -(equity * max_daily_loss_pct / 100.0);
    registry.set_gauge(
        PLATFORM_ALGO_DAILY_LOSS_BREACH,
        "Whether the platform algo bot breached its daily loss limit (1/0)",
        &labels,
        if daily_breach { 1.0 } else { 0.0 },
    );
    record_kill_switch(registry, bot_id, kill_switch);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::master::MasterDecision;
    use observability::metrics::Registry;

    #[test]
    fn decision_reason_classifies_risk_gates() {
        let kill = serde_json::json!({"kill_switch": true, "ensemble": [], "veto_reasons": [], "voting_count": 3});
        assert_eq!(reason_code("NO_TRADE", &kill, &serde_json::json!([])), "kill_switch");

        let veto = serde_json::json!({"kill_switch": false, "veto_reasons": ["orderflow_vpin: veto"], "ensemble": [], "voting_count": 3});
        assert_eq!(reason_code("NO_TRADE", &veto, &serde_json::json!([])), "veto");

        let quorum = serde_json::json!({"ensemble": ["insufficient voting quorum: 2 < 3"], "voting_count": 2});
        assert_eq!(reason_code("WAIT", &quorum, &serde_json::json!([])), "quorum");

        assert_eq!(reason_code("BUY", &serde_json::json!({}), &serde_json::json!([])), "signal");
    }

    #[test]
    fn record_decision_updates_both_counters() {
        let registry = Registry::new();
        let decision = MasterDecision::no_trade("BTCUSDT", 1, "kill switch");
        let mut decision = decision;
        decision.explanation = serde_json::json!({"kill_switch": true});
        record_decision(&registry, &decision);
        let labels = Labels::new(&[("decision", "no_trade")]);
        assert_eq!(registry.counter(PLATFORM_ALGO_DECISIONS, &labels), 1);
        let reason_labels = Labels::new(&[("decision", "no_trade"), ("reason", "kill_switch")]);
        assert_eq!(registry.counter(PLATFORM_ALGO_DECISION_REASONS, &reason_labels), 1);
    }

    #[test]
    fn block_reason_codes_are_bounded() {
        assert_eq!(block_reason_code("kill switch engaged"), "kill_switch");
        assert_eq!(block_reason_code("symbol cooldown active"), "cooldown");
        assert_eq!(block_reason_code("max daily loss reached"), "daily_loss");
        assert_eq!(block_reason_code("something new"), "blocked");
    }
}
