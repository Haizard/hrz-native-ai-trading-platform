//! Platform-owned paper execution bridge.
//!
//! Converts a [`MasterDecision`] into idempotent paper order intents, enforces
//! platform risk gates, simulates fills, and updates a [`Portfolio`]. No live
//! venue I/O happens here; the caller persists the resulting orders/positions.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::config::{BotMode, BotStatus, PlatformBotConfig};
use crate::master::{MasterDecision, TradeDecision};
use crate::portfolio::{ClosedTrade, OpenPosition, Portfolio, PositionSide};
use crate::slave::{SlaveDirection, SlaveReport};

/// Default paper capital when a bot row has none configured.
pub const DEFAULT_PAPER_CAPITAL: f64 = 10_000.0;

/// Paper fill assumptions and fallback bracket distances.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PaperExecutionConfig {
    /// Fee in basis points per fill side.
    pub fee_bps: f64,
    /// Adverse slippage in basis points on market fills.
    pub slippage_bps: f64,
    /// Fallback stop distance in percent when no valid setup bracket exists.
    pub default_stop_pct: f64,
    /// Fallback target distance in percent when no valid setup bracket exists.
    pub default_target_pct: f64,
}

impl Default for PaperExecutionConfig {
    fn default() -> Self {
        Self {
            fee_bps: 4.0,
            slippage_bps: 2.0,
            default_stop_pct: 1.0,
            default_target_pct: 2.0,
        }
    }
}

/// One price bar used for fill simulation and open-position management.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PriceBar {
    /// Open price.
    pub open: f64,
    /// High price.
    pub high: f64,
    /// Low price.
    pub low: f64,
    /// Close price.
    pub close: f64,
    /// Close timestamp (bar open + timeframe), unix ns.
    pub bar_close_ns: i64,
}

/// What an order does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderAction {
    /// Open a new position.
    Entry,
    /// Close an existing position.
    Exit,
}

impl OrderAction {
    /// Lowercase label for persistence.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Entry => "entry",
            Self::Exit => "exit",
        }
    }
}

/// Order side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderSide {
    /// Buy order.
    Buy,
    /// Sell order.
    Sell,
}

impl OrderSide {
    /// Lowercase label for persistence.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Buy => "buy",
            Self::Sell => "sell",
        }
    }

    fn as_position_side(self) -> PositionSide {
        match self {
            Self::Buy => PositionSide::Long,
            Self::Sell => PositionSide::Short,
        }
    }
}

/// A simulated paper order fill (already "filled" in paper mode).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderIntent {
    /// Idempotency key (bot/symbol/action/side/bar).
    pub client_order_id: String,
    /// Symbol.
    pub symbol: String,
    /// Entry or exit.
    pub action: OrderAction,
    /// Buy or sell.
    pub side: OrderSide,
    /// Base-asset quantity.
    pub quantity: f64,
    /// Simulated fill price.
    pub price: f64,
    /// Filled notional (quote currency).
    pub notional: f64,
    /// Fee paid on the fill.
    pub fee: f64,
    /// Stop-loss level for an entry.
    pub stop_loss: Option<f64>,
    /// Take-profit level for an entry.
    pub take_profit: Option<f64>,
    /// Why the order was emitted.
    pub reason: String,
    /// Fill timestamp, unix ns.
    pub filled_at_ns: i64,
}

/// Outcome status of executing one master decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    /// An order was emitted and simulated as filled.
    Filled,
    /// Decision did not require an order (WAIT/NO_TRADE/position held).
    NoAction,
    /// Risk or safety gate blocked the action.
    Blocked,
}

/// Full execution outcome for one symbol/decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutionOutcome {
    /// Status.
    pub status: ExecutionStatus,
    /// Human-auditable reason.
    pub reason: String,
    /// Orders emitted (0 or 1 in v1).
    pub orders: Vec<OrderIntent>,
    /// Closed trade, if this outcome closed an open position.
    pub closed: Option<ClosedTrade>,
    /// Opened position, if this outcome opened a position.
    pub opened: Option<OpenPosition>,
}

impl ExecutionOutcome {
    /// Construct a no-action outcome.
    #[must_use]
    pub fn no_action(reason: impl Into<String>) -> Self {
        Self {
            status: ExecutionStatus::NoAction,
            reason: reason.into(),
            orders: Vec::new(),
            closed: None,
            opened: None,
        }
    }

    /// Construct a blocked outcome.
    #[must_use]
    pub fn blocked(reason: impl Into<String>) -> Self {
        Self {
            status: ExecutionStatus::Blocked,
            reason: reason.into(),
            orders: Vec::new(),
            closed: None,
            opened: None,
        }
    }
}

/// Execute one master decision in paper mode.
///
/// Mutates `portfolio` when an order fills. Idempotency keys are checked before
/// any mutation so replaying the same decision/bar is a no-op.
pub fn execute_paper_decision(
    portfolio: &mut Portfolio,
    config: &PlatformBotConfig,
    exec: &PaperExecutionConfig,
    bot_key: &str,
    decision: &MasterDecision,
    bar: &PriceBar,
    now_ns: i64,
) -> ExecutionOutcome {
    let symbol = decision.symbol.trim().to_uppercase();
    if symbol.is_empty() {
        return ExecutionOutcome::blocked("decision has no symbol");
    }
    if !valid_bar(bar) {
        return ExecutionOutcome::blocked("invalid/empty price bar");
    }

    // Existing position management: stops/targets are risk-reducing and run
    // even when the bot is paused or killed. Opposite-signal exits require an
    // active, non-killed bot.
    if let Some(position) = portfolio.position_for(&symbol).cloned() {
        return manage_open_position(
            portfolio, config, exec, bot_key, decision, bar, now_ns, &position,
        );
    }

    if config.mode != BotMode::Paper {
        return ExecutionOutcome::blocked("live mode is not enabled (paper only)");
    }
    if config.kill_switch || config.status == BotStatus::Killed {
        return ExecutionOutcome::blocked("kill switch engaged");
    }
    if config.status != BotStatus::Active {
        return ExecutionOutcome::blocked("bot is not active");
    }

    let side = match decision.decision {
        TradeDecision::Buy => OrderSide::Buy,
        TradeDecision::Sell => OrderSide::Sell,
        TradeDecision::Wait => return ExecutionOutcome::no_action("decision is WAIT"),
        TradeDecision::NoTrade => return ExecutionOutcome::no_action("decision is NO_TRADE"),
    };

    if let Some(last) = portfolio.last_trade_at(&symbol) {
        let cooldown_ns = (config.risk.symbol_cooldown_sec as i64).saturating_mul(1_000_000_000);
        if cooldown_ns > 0 && now_ns.saturating_sub(last) < cooldown_ns {
            return ExecutionOutcome::blocked("symbol cooldown active");
        }
    }

    if portfolio.open_count() >= config.risk.max_open_positions as usize {
        return ExecutionOutcome::blocked("max open positions reached");
    }

    if portfolio.capital() <= 0.0 {
        return ExecutionOutcome::blocked("capital not configured");
    }

    let mut prices = HashMap::new();
    prices.insert(symbol.clone(), bar.close);
    let equity = portfolio.equity(&prices);
    if !equity.is_finite() || equity <= 0.0 {
        return ExecutionOutcome::blocked("equity is not positive");
    }

    if config.risk.max_daily_loss_pct > 0.0 {
        let max_loss = equity * config.risk.max_daily_loss_pct / 100.0;
        if portfolio.realized_pnl_today(now_ns) <= -max_loss {
            return ExecutionOutcome::blocked("max daily loss reached");
        }
    }

    let max_position_pct = config.risk.max_position_pct;
    if !max_position_pct.is_finite() || max_position_pct <= 0.0 {
        return ExecutionOutcome::blocked("max position percent is invalid");
    }
    let notional_budget = equity * max_position_pct / 100.0;
    let fill_price = market_fill_price(side, bar.close, exec.slippage_bps);
    if !fill_price.is_finite() || fill_price <= 0.0 {
        return ExecutionOutcome::blocked("invalid entry fill price");
    }
    let quantity = notional_budget / fill_price;
    if !quantity.is_finite() || quantity <= 0.0 {
        return ExecutionOutcome::blocked("computed quantity is zero");
    }

    let client_order_id = format!(
        "{bot_key}:{symbol}:entry:{}:{}",
        side.as_str(),
        bar.bar_close_ns
    );
    if portfolio.has_processed_order(&client_order_id) {
        return ExecutionOutcome::no_action(format!("duplicate order {client_order_id}"));
    }

    let (stop_loss, take_profit) = bracket_levels(decision, side, fill_price, exec);
    let notional = quantity * fill_price;
    let fee = notional * exec.fee_bps / 10_000.0;
    let position = OpenPosition {
        symbol: symbol.clone(),
        side: side.as_position_side(),
        quantity,
        entry_price: fill_price,
        stop_loss,
        take_profit,
        entry_fee: fee,
        opened_at_ns: now_ns,
    };
    portfolio.open_position(position.clone());
    portfolio.record_trade_time(&symbol, now_ns);
    portfolio.mark_order_processed(&client_order_id);

    let order = OrderIntent {
        client_order_id,
        symbol,
        action: OrderAction::Entry,
        side,
        quantity,
        price: fill_price,
        notional,
        fee,
        stop_loss: Some(stop_loss),
        take_profit: Some(take_profit),
        reason: format!("master {} signal", match side {
            OrderSide::Buy => "BUY",
            OrderSide::Sell => "SELL",
        }),
        filled_at_ns: now_ns,
    };

    ExecutionOutcome {
        status: ExecutionStatus::Filled,
        reason: "entry filled (paper)".to_string(),
        orders: vec![order],
        closed: None,
        opened: Some(position),
    }
}

#[allow(clippy::too_many_arguments)]
fn manage_open_position(
    portfolio: &mut Portfolio,
    config: &PlatformBotConfig,
    exec: &PaperExecutionConfig,
    bot_key: &str,
    decision: &MasterDecision,
    bar: &PriceBar,
    now_ns: i64,
    position: &OpenPosition,
) -> ExecutionOutcome {
    let symbol = position.symbol.clone();
    let mut exit: Option<(f64, &'static str)> = None;

    match position.side {
        PositionSide::Long => {
            if position.stop_loss > 0.0 && bar.low <= position.stop_loss {
                let fill = if bar.open <= position.stop_loss {
                    bar.open
                } else {
                    position.stop_loss
                };
                exit = Some((fill, "stop_loss"));
            } else if position.take_profit > 0.0 && bar.high >= position.take_profit {
                let fill = if bar.open >= position.take_profit {
                    bar.open
                } else {
                    position.take_profit
                };
                exit = Some((fill, "take_profit"));
            }
        }
        PositionSide::Short => {
            if position.stop_loss > 0.0 && bar.high >= position.stop_loss {
                let fill = if bar.open >= position.stop_loss {
                    bar.open
                } else {
                    position.stop_loss
                };
                exit = Some((fill, "stop_loss"));
            } else if position.take_profit > 0.0 && bar.low <= position.take_profit {
                let fill = if bar.open <= position.take_profit {
                    bar.open
                } else {
                    position.take_profit
                };
                exit = Some((fill, "take_profit"));
            }
        }
    }

    let active = config.status == BotStatus::Active
        && !config.kill_switch
        && config.mode == BotMode::Paper;
    if exit.is_none() && active {
        let opposite = matches!(
            (position.side, decision.decision),
            (PositionSide::Long, TradeDecision::Sell)
                | (PositionSide::Short, TradeDecision::Buy)
        );
        if opposite {
            let close_side = match position.side {
                PositionSide::Long => OrderSide::Sell,
                PositionSide::Short => OrderSide::Buy,
            };
            let fill = market_fill_price(close_side, bar.close, exec.slippage_bps);
            exit = Some((fill, "opposite_signal"));
        }
    }

    let Some((exit_price, reason)) = exit else {
        return ExecutionOutcome::no_action("position open; no exit trigger");
    };
    if !exit_price.is_finite() || exit_price <= 0.0 {
        return ExecutionOutcome::blocked("invalid exit fill price");
    }

    let close_side = match position.side {
        PositionSide::Long => OrderSide::Sell,
        PositionSide::Short => OrderSide::Buy,
    };
    let client_order_id = format!(
        "{bot_key}:{symbol}:exit:{}:{}",
        position.side.as_str(),
        bar.bar_close_ns
    );
    if portfolio.has_processed_order(&client_order_id) {
        return ExecutionOutcome::no_action(format!("duplicate order {client_order_id}"));
    }

    let exit_notional = position.quantity * exit_price;
    let exit_fee = exit_notional * exec.fee_bps / 10_000.0;
    let Some(closed) = portfolio.close_position(&symbol, exit_price, exit_fee, now_ns, reason)
    else {
        return ExecutionOutcome::no_action("position disappeared before close");
    };
    portfolio.mark_order_processed(&client_order_id);

    let order = OrderIntent {
        client_order_id,
        symbol,
        action: OrderAction::Exit,
        side: close_side,
        quantity: position.quantity,
        price: exit_price,
        notional: exit_notional,
        fee: exit_fee,
        stop_loss: None,
        take_profit: None,
        reason: reason.to_string(),
        filled_at_ns: now_ns,
    };
    ExecutionOutcome {
        status: ExecutionStatus::Filled,
        reason: format!("exit filled (paper): {reason}"),
        orders: vec![order],
        closed: Some(closed),
        opened: None,
    }
}

fn valid_bar(bar: &PriceBar) -> bool {
    [bar.open, bar.high, bar.low, bar.close]
        .iter()
        .all(|v| v.is_finite() && *v > 0.0)
}

fn market_fill_price(side: OrderSide, price: f64, slippage_bps: f64) -> f64 {
    let slip = slippage_bps.max(0.0) / 10_000.0;
    match side {
        OrderSide::Buy => price * (1.0 + slip),
        OrderSide::Sell => price * (1.0 - slip),
    }
}

fn bracket_levels(
    decision: &MasterDecision,
    side: OrderSide,
    fill_price: f64,
    exec: &PaperExecutionConfig,
) -> (f64, f64) {
    if let Some((stop, target)) = setup_bracket(decision, side, fill_price) {
        return (stop, target);
    }
    let stop_pct = exec.default_stop_pct.max(0.0) / 100.0;
    let target_pct = exec.default_target_pct.max(0.0) / 100.0;
    match side {
        OrderSide::Buy => (
            fill_price * (1.0 - stop_pct),
            fill_price * (1.0 + target_pct),
        ),
        OrderSide::Sell => (
            fill_price * (1.0 + stop_pct),
            fill_price * (1.0 - target_pct),
        ),
    }
}

fn setup_bracket(
    decision: &MasterDecision,
    side: OrderSide,
    fill_price: f64,
) -> Option<(f64, f64)> {
    let wanted = match side {
        OrderSide::Buy => SlaveDirection::Bullish,
        OrderSide::Sell => SlaveDirection::Bearish,
    };
    for report in &decision.slave_reports {
        // A chart/research-only Alchemist report must not alter execution brackets.
        if matches!(report.slave_id.as_str(), "alchemist_msnr" | "apa_trading_physiology" | "flipping_markets") && !report.vote_eligible {
            continue;
        }
        if let Some((stop, target)) = setup_from_report(report, wanted, fill_price) {
            return Some((stop, target));
        }
    }
    None
}

fn setup_from_report(
    report: &SlaveReport,
    wanted: SlaveDirection,
    fill_price: f64,
) -> Option<(f64, f64)> {
    if report.direction != wanted {
        return None;
    }
    let setup = report.setup.as_ref()?;
    let dir = setup
        .get("direction")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let direction_matches = match wanted {
        SlaveDirection::Bullish => dir.contains("bull"),
        SlaveDirection::Bearish => dir.contains("bear"),
        _ => false,
    };
    if !direction_matches {
        return None;
    }
    let stop = setup.get("stop").and_then(|v| v.as_f64())?;
    let target = setup
        .get("take_profit")
        .and_then(|v| v.as_f64())
        .or_else(|| {
            setup
                .get("targets")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
                .and_then(|v| v.as_f64())
        })?;
    let valid = match wanted {
        SlaveDirection::Bullish => stop > 0.0 && stop < fill_price && target > fill_price,
        SlaveDirection::Bearish => stop > fill_price && target > 0.0 && target < fill_price,
        _ => false,
    };
    valid.then_some((stop, target))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PlatformBotConfig;
    use crate::master::MasterDecision;
    use crate::slave::{SlaveDirection, SlaveReport};

    fn active_config() -> PlatformBotConfig {
        let mut cfg = PlatformBotConfig::paper_v1("test-bot", "binance", vec!["BTCUSDT".into()]);
        cfg.status = BotStatus::Active;
        cfg.capital = 10_000.0;
        cfg.risk.symbol_cooldown_sec = 0;
        cfg
    }

    fn decision(symbol: &str, d: TradeDecision, as_of: i64) -> MasterDecision {
        MasterDecision {
            symbol: symbol.into(),
            as_of_ns: as_of,
            decision: d,
            score: 0.8,
            confidence: 0.8,
            used_sources: vec!["structure".into()],
            ignored_sources: vec![],
            disagreements: vec![],
            explanation: serde_json::json!({}),
            slave_reports: vec![],
        }
    }

    fn bar(close: f64, close_ns: i64) -> PriceBar {
        PriceBar {
            open: close,
            high: close * 1.001,
            low: close * 0.999,
            close,
            bar_close_ns: close_ns,
        }
    }

    #[test]
    fn wait_and_no_trade_are_no_action() {
        let mut pf = Portfolio::new(10_000.0);
        let cfg = active_config();
        let exec = PaperExecutionConfig::default();
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Wait, 1),
            &bar(100.0, 10),
            1,
        );
        assert_eq!(out.status, ExecutionStatus::NoAction);
        assert!(out.orders.is_empty());
    }

    #[test]
    fn kill_switch_and_paused_block_entries() {
        let mut pf = Portfolio::new(10_000.0);
        let exec = PaperExecutionConfig::default();
        let mut cfg = active_config();
        cfg.kill_switch = true;
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 1),
            &bar(100.0, 10),
            1,
        );
        assert_eq!(out.status, ExecutionStatus::Blocked);
        assert_eq!(pf.open_count(), 0);

        cfg.kill_switch = false;
        cfg.status = BotStatus::Paused;
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 1),
            &bar(100.0, 10),
            1,
        );
        assert_eq!(out.status, ExecutionStatus::Blocked);
    }

    #[test]
    fn buy_position_sized_by_max_position_pct_and_is_idempotent() {
        let mut pf = Portfolio::new(10_000.0);
        let cfg = active_config();
        let exec = PaperExecutionConfig::default();
        let d = decision("BTCUSDT", TradeDecision::Buy, 1);
        let out = execute_paper_decision(&mut pf, &cfg, &exec, "bot-1", &d, &bar(100.0, 10), 1);
        assert_eq!(out.status, ExecutionStatus::Filled, "{}", out.reason);
        // max_position_pct = 5% => notional 500 at fill 100.02 => qty ~4.999
        let pos = pf.position_for("BTCUSDT").expect("position opened");
        assert_eq!(pos.side, PositionSide::Long);
        assert!((pos.entry_price - 100.02).abs() < 1e-9);
        assert!((pos.quantity * pos.entry_price - 500.0).abs() < 1e-6);

        // Replaying same decision/bar must not open another position.
        let out2 = execute_paper_decision(&mut pf, &cfg, &exec, "bot-1", &d, &bar(100.0, 10), 1);
        assert_eq!(out2.status, ExecutionStatus::NoAction);
        assert_eq!(pf.open_count(), 1);
    }

    #[test]
    fn take_profit_closes_long_with_net_pnl() {
        let mut pf = Portfolio::new(10_000.0);
        let cfg = active_config();
        let exec = PaperExecutionConfig::default();
        let d = decision("BTCUSDT", TradeDecision::Buy, 1);
        let out = execute_paper_decision(&mut pf, &cfg, &exec, "bot-1", &d, &bar(100.0, 10), 1);
        let pos = out.opened.expect("opened");
        let mut tp_bar = bar(101.5, 20);
        tp_bar.high = pos.take_profit + 0.5;
        tp_bar.low = 99.5;
        let out2 = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Wait, 2),
            &tp_bar,
            2,
        );
        assert_eq!(out2.status, ExecutionStatus::Filled, "{}", out2.reason);
        let closed = out2.closed.expect("closed");
        assert_eq!(closed.exit_reason, "take_profit");
        assert!((closed.exit_price - pos.take_profit).abs() < 1e-9);
        assert!(closed.realized_pnl > 0.0);
        assert_eq!(pf.open_count(), 0);
    }

    #[test]
    fn opposite_signal_closes_short() {
        let mut pf = Portfolio::new(10_000.0);
        let cfg = active_config();
        let exec = PaperExecutionConfig::default();
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Sell, 1),
            &bar(100.0, 10),
            1,
        );
        assert_eq!(out.status, ExecutionStatus::Filled, "{}", out.reason);
        assert_eq!(
            pf.position_for("BTCUSDT").unwrap().side,
            PositionSide::Short
        );
        let out2 = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 2),
            &bar(99.0, 20),
            2,
        );
        assert_eq!(out2.status, ExecutionStatus::Filled, "{}", out2.reason);
        assert_eq!(out2.closed.unwrap().exit_reason, "opposite_signal");
        assert_eq!(pf.open_count(), 0);
    }

    #[test]
    fn cooldown_and_max_open_positions_block() {
        let mut pf = Portfolio::new(10_000.0);
        let mut cfg = active_config();
        cfg.risk.symbol_cooldown_sec = 300;
        let exec = PaperExecutionConfig::default();
        let _ = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 1),
            &bar(100.0, 10),
            100 * 1_000_000_000,
        );
        // force close directly to leave no open position
        pf.close_position("BTCUSDT", 101.0, 0.0, 200 * 1_000_000_000, "test")
            .unwrap();
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 2),
            &bar(101.0, 300 * 1_000_000_000),
            250 * 1_000_000_000,
        );
        assert_eq!(out.status, ExecutionStatus::Blocked);
        assert!(out.reason.contains("cooldown"), "{}", out.reason);

        cfg.risk.symbol_cooldown_sec = 0;
        cfg.risk.max_open_positions = 1;
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("ETHUSDT", TradeDecision::Buy, 3),
            &bar(50.0, 400 * 1_000_000_000),
            400 * 1_000_000_000,
        );
        assert_eq!(out.status, ExecutionStatus::Filled, "{}", out.reason);
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("SOLUSDT", TradeDecision::Buy, 4),
            &bar(20.0, 500 * 1_000_000_000),
            500 * 1_000_000_000,
        );
        assert_eq!(out.status, ExecutionStatus::Blocked);
        assert!(out.reason.contains("max open positions"), "{}", out.reason);
    }

    #[test]
    fn daily_loss_limit_blocks_new_entries() {
        let mut pf = Portfolio::new(100.0);
        let cfg = active_config();
        // simulate realized loss of 2.0 (2% default max daily loss) today
        let now = 10 * crate::portfolio::NANOS_PER_DAY + 1_000;
        pf.open_position(OpenPosition {
            symbol: "OLD".into(),
            side: PositionSide::Long,
            quantity: 1.0,
            entry_price: 10.0,
            stop_loss: 1.0,
            take_profit: 20.0,
            entry_fee: 0.0,
            opened_at_ns: now,
        });
        pf.close_position("OLD", 8.0, 0.0, now, "test").unwrap();
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &PaperExecutionConfig::default(),
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 1),
            &bar(100.0, now + 1),
            now + 1,
        );
        assert_eq!(out.status, ExecutionStatus::Blocked);
        assert!(out.reason.contains("daily loss"), "{}", out.reason);
    }

    #[test]
    fn setup_bracket_is_used_when_valid() {
        let mut pf = Portfolio::new(10_000.0);
        let cfg = active_config();
        let mut d = decision("BTCUSDT", TradeDecision::Buy, 1);
        d.slave_reports.push(SlaveReport {
            slave_id: "scanner_setup".into(),
            symbol: "BTCUSDT".into(),
            as_of_ns: 1,
            ladder: vec!["5m".into()],
            direction: SlaveDirection::Bullish,
            strength: 0.8,
            confidence: 0.6,
            vote_eligible: true,
            veto: false,
            per_frame: vec![],
            cross_frame: serde_json::Value::Null,
            setup: Some(serde_json::json!({
                "direction": "Bullish",
                "stop": 98.0,
                "targets": [106.0, 109.0]
            })),
            data_quality: serde_json::json!({"ok": true}),
            limitations: vec![],
            evidence: vec![],
        });
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &PaperExecutionConfig::default(),
            "bot-1",
            &d,
            &bar(100.0, 10),
            1,
        );
        assert_eq!(out.status, ExecutionStatus::Filled, "{}", out.reason);
        let pos = out.opened.unwrap();
        assert!((pos.stop_loss - 98.0).abs() < 1e-9);
        assert!((pos.take_profit - 106.0).abs() < 1e-9);
    }

    #[test]
    fn live_mode_is_blocked() {
        let mut pf = Portfolio::new(10_000.0);
        let mut cfg = active_config();
        cfg.mode = BotMode::Live;
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &PaperExecutionConfig::default(),
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 1),
            &bar(100.0, 10),
            1,
        );
        assert_eq!(out.status, ExecutionStatus::Blocked);
        assert!(out.reason.contains("live"), "{}", out.reason);
    }
}
