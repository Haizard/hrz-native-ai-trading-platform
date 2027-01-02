//! Platform-owned paper execution bridge.
//!
//! Converts a [`MasterDecision`] into idempotent paper order intents, enforces
//! platform risk gates, simulates fills, and updates a [`Portfolio`]. No live
//! venue I/O happens here; the caller persists the resulting orders/positions.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::config::{BotMode, BotStatus, PlatformBotConfig};
use crate::master::{MasterDecision, TradeDecision};
use crate::portfolio::{ClosedTrade, OpenPosition, Portfolio, PositionLeg, PositionSide};
use crate::slave::{SlaveDirection, SlaveReport};

/// Default paper capital when a bot row has none configured.
pub const DEFAULT_PAPER_CAPITAL: f64 = 10_000.0;

/// Deterministic protective hedge rule for an open primary position.
///
/// The rule is deliberately small and fully deterministic so the backtester
/// can decide whether a candidate is worth trading: when a primary position
/// has moved against itself by at least `trigger_pct`, one opposite-side hedge
/// leg is opened at `ratio` of the primary entry notional. The hedge leg has
/// its own stop/target, exits on them independently, and is closed at market
/// once the primary leg is gone. At most one hedge leg can exist per primary
/// position. Disabled by default, so a bot that never opts in behaves exactly
/// as it did before.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HedgeRule {
    /// Master switch.
    pub enabled: bool,
    /// Adverse excursion from the primary entry, in percent, that arms the hedge.
    pub trigger_pct: f64,
    /// Hedge notional as a fraction of the primary entry notional, in (0, 1].
    pub ratio: f64,
    /// Hedge stop distance in percent from the hedge entry.
    pub stop_pct: f64,
    /// Hedge target distance in percent from the hedge entry.
    pub target_pct: f64,
}

impl Default for HedgeRule {
    fn default() -> Self {
        Self {
            enabled: false,
            trigger_pct: 0.6,
            ratio: 0.5,
            stop_pct: 1.0,
            target_pct: 1.5,
        }
    }
}

impl HedgeRule {
    /// Whether the rule is switched on and every parameter is usable.
    #[must_use]
    pub fn is_usable(&self) -> bool {
        self.enabled
            && self.trigger_pct.is_finite()
            && self.trigger_pct > 0.0
            && self.ratio.is_finite()
            && self.ratio > 0.0
            && self.ratio <= 1.0
            && self.stop_pct.is_finite()
            && self.stop_pct > 0.0
            && self.target_pct.is_finite()
            && self.target_pct > 0.0
    }
}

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
    /// Deterministic hedge rule applied to open primary positions.
    #[serde(default)]
    pub hedge: HedgeRule,
}

impl Default for PaperExecutionConfig {
    fn default() -> Self {
        Self {
            fee_bps: 4.0,
            slippage_bps: 2.0,
            default_stop_pct: 1.0,
            default_target_pct: 2.0,
            hedge: HedgeRule::default(),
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
    /// Which leg of the symbol's exposure this order belongs to.
    #[serde(default)]
    pub leg: PositionLeg,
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
    // A hedge leg without its primary is closed by `manage_hedge_leg` in the
    // same bar; until then no new directional entry may stack on top of it.
    if portfolio.hedge_for(&symbol).is_some() {
        return ExecutionOutcome::blocked("hedge leg still open for symbol");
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

    if portfolio.primary_open_count() >= config.risk.max_open_positions as usize {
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
        leg: PositionLeg::Primary,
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
        leg: PositionLeg::Primary,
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
        leg: PositionLeg::Primary,
    };
    ExecutionOutcome {
        status: ExecutionStatus::Filled,
        reason: format!("exit filled (paper): {reason}"),
        orders: vec![order],
        closed: Some(closed),
        opened: None,
    }
}

/// Apply the deterministic hedge rule for one symbol on one bar.
///
/// Runs after [`execute_paper_decision`] on the same bar. It never opens or
/// modifies a primary position: it only manages the hedge leg -- opening it
/// when the trigger is armed, closing it on its own stop/target, or closing it
/// at market once the primary leg is gone.
///
/// Risk-reducing hedge exits run even when the bot is paused or killed;
/// opening a hedge leg requires an active paper bot.
pub fn manage_hedge_leg(
    portfolio: &mut Portfolio,
    config: &PlatformBotConfig,
    exec: &PaperExecutionConfig,
    bot_key: &str,
    symbol: &str,
    bar: &PriceBar,
    now_ns: i64,
) -> ExecutionOutcome {
    let symbol = symbol.trim().to_uppercase();
    if symbol.is_empty() {
        return ExecutionOutcome::blocked("no symbol for hedge pass");
    }
    if !valid_bar(bar) {
        return ExecutionOutcome::blocked("invalid/empty price bar");
    }
    let rule = exec.hedge;
    if !rule.is_usable() {
        return ExecutionOutcome::no_action(if rule.enabled {
            "hedge rule parameters are invalid"
        } else {
            "hedge rule disabled"
        });
    }

    let primary = portfolio.position_for(&symbol).cloned();
    let hedge = portfolio.hedge_for(&symbol).cloned();

    if let Some(hedge) = hedge {
        if let Some((exit_price, reason)) = hedge_exit(&hedge, bar) {
            return close_hedge_leg(
                portfolio, exec, bot_key, &hedge, exit_price, reason, bar.bar_close_ns, now_ns,
            );
        }
        if primary.is_none() {
            let close_side = opposite_order_side(hedge.side);
            let fill = market_fill_price(close_side, bar.close, exec.slippage_bps);
            return close_hedge_leg(
                portfolio,
                exec,
                bot_key,
                &hedge,
                fill,
                "primary_closed",
                bar.bar_close_ns,
                now_ns,
            );
        }
        return ExecutionOutcome::no_action("hedge leg open; no exit trigger");
    }

    let Some(primary) = primary else {
        return ExecutionOutcome::no_action("no primary position to hedge");
    };
    if now_ns <= primary.opened_at_ns {
        return ExecutionOutcome::no_action("hedge cannot open on the primary entry bar");
    }
    let active = config.mode == BotMode::Paper
        && !config.kill_switch
        && config.status == BotStatus::Active;
    if !active {
        return ExecutionOutcome::blocked("hedge requires an active paper bot");
    }

    let excursion = adverse_excursion_pct(&primary, bar.close);
    if !excursion.is_finite() || excursion < rule.trigger_pct {
        return ExecutionOutcome::no_action("hedge trigger not reached");
    }

    let mut prices = HashMap::new();
    prices.insert(symbol.clone(), bar.close);
    let equity = portfolio.equity(&prices);
    if !equity.is_finite() || equity <= 0.0 {
        return ExecutionOutcome::blocked("equity is not positive");
    }

    let primary_notional = primary.quantity * primary.entry_price;
    let budget = (primary_notional * rule.ratio).min(equity * config.risk.max_position_pct / 100.0);
    if !budget.is_finite() || budget <= 0.0 {
        return ExecutionOutcome::blocked("hedge notional is zero");
    }

    let side = opposite_order_side(primary.side);
    let fill_price = market_fill_price(side, bar.close, exec.slippage_bps);
    if !fill_price.is_finite() || fill_price <= 0.0 {
        return ExecutionOutcome::blocked("invalid hedge fill price");
    }
    let quantity = budget / fill_price;
    if !quantity.is_finite() || quantity <= 0.0 {
        return ExecutionOutcome::blocked("computed hedge quantity is zero");
    }

    // Keyed by the primary entry, so one primary position can never collect a
    // second hedge leg even if the first one already exited.
    let client_order_id = format!(
        "{bot_key}:{symbol}:hedge_entry:{}:{}",
        side.as_str(),
        primary.opened_at_ns
    );
    if portfolio.has_processed_order(&client_order_id) {
        return ExecutionOutcome::no_action(format!("duplicate order {client_order_id}"));
    }

    let stop_pct = rule.stop_pct / 100.0;
    let target_pct = rule.target_pct / 100.0;
    let (stop_loss, take_profit) = match side {
        OrderSide::Buy => (
            fill_price * (1.0 - stop_pct),
            fill_price * (1.0 + target_pct),
        ),
        OrderSide::Sell => (
            fill_price * (1.0 + stop_pct),
            fill_price * (1.0 - target_pct),
        ),
    };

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
        leg: PositionLeg::Hedge,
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
        reason: format!(
            "hedge rule: adverse excursion {excursion:.3}% >= {:.3}%",
            rule.trigger_pct
        ),
        filled_at_ns: now_ns,
        leg: PositionLeg::Hedge,
    };
    ExecutionOutcome {
        status: ExecutionStatus::Filled,
        reason: "hedge entry filled (paper)".to_string(),
        orders: vec![order],
        closed: None,
        opened: Some(position),
    }
}

fn opposite_order_side(side: PositionSide) -> OrderSide {
    match side {
        PositionSide::Long => OrderSide::Sell,
        PositionSide::Short => OrderSide::Buy,
    }
}

/// Percent the primary position is under water at `price` (negative = in profit).
fn adverse_excursion_pct(position: &OpenPosition, price: f64) -> f64 {
    if !position.entry_price.is_finite() || position.entry_price <= 0.0 || !price.is_finite() {
        return f64::NAN;
    }
    match position.side {
        PositionSide::Long => (position.entry_price - price) / position.entry_price * 100.0,
        PositionSide::Short => (price - position.entry_price) / position.entry_price * 100.0,
    }
}

fn hedge_exit(hedge: &OpenPosition, bar: &PriceBar) -> Option<(f64, &'static str)> {
    match hedge.side {
        PositionSide::Long => {
            if hedge.stop_loss > 0.0 && bar.low <= hedge.stop_loss {
                let fill = if bar.open <= hedge.stop_loss {
                    bar.open
                } else {
                    hedge.stop_loss
                };
                Some((fill, "hedge_stop_loss"))
            } else if hedge.take_profit > 0.0 && bar.high >= hedge.take_profit {
                let fill = if bar.open >= hedge.take_profit {
                    bar.open
                } else {
                    hedge.take_profit
                };
                Some((fill, "hedge_take_profit"))
            } else {
                None
            }
        }
        PositionSide::Short => {
            if hedge.stop_loss > 0.0 && bar.high >= hedge.stop_loss {
                let fill = if bar.open >= hedge.stop_loss {
                    bar.open
                } else {
                    hedge.stop_loss
                };
                Some((fill, "hedge_stop_loss"))
            } else if hedge.take_profit > 0.0 && bar.low <= hedge.take_profit {
                let fill = if bar.open <= hedge.take_profit {
                    bar.open
                } else {
                    hedge.take_profit
                };
                Some((fill, "hedge_take_profit"))
            } else {
                None
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn close_hedge_leg(
    portfolio: &mut Portfolio,
    exec: &PaperExecutionConfig,
    bot_key: &str,
    hedge: &OpenPosition,
    exit_price: f64,
    reason: &'static str,
    bar_close_ns: i64,
    now_ns: i64,
) -> ExecutionOutcome {
    if !exit_price.is_finite() || exit_price <= 0.0 {
        return ExecutionOutcome::blocked("invalid hedge exit fill price");
    }
    let close_side = opposite_order_side(hedge.side);
    let client_order_id = format!(
        "{bot_key}:{}:hedge_exit:{}:{}",
        hedge.symbol,
        hedge.side.as_str(),
        bar_close_ns
    );
    if portfolio.has_processed_order(&client_order_id) {
        return ExecutionOutcome::no_action(format!("duplicate order {client_order_id}"));
    }
    let exit_notional = hedge.quantity * exit_price;
    let exit_fee = exit_notional * exec.fee_bps / 10_000.0;
    let Some(closed) = portfolio.close_leg(
        &hedge.symbol,
        PositionLeg::Hedge,
        exit_price,
        exit_fee,
        now_ns,
        reason,
    ) else {
        return ExecutionOutcome::no_action("hedge leg disappeared before close");
    };
    portfolio.mark_order_processed(&client_order_id);

    let order = OrderIntent {
        client_order_id,
        symbol: hedge.symbol.clone(),
        action: OrderAction::Exit,
        side: close_side,
        quantity: hedge.quantity,
        price: exit_price,
        notional: exit_notional,
        fee: exit_fee,
        stop_loss: None,
        take_profit: None,
        reason: reason.to_string(),
        filled_at_ns: now_ns,
        leg: PositionLeg::Hedge,
    };
    ExecutionOutcome {
        status: ExecutionStatus::Filled,
        reason: format!("hedge exit filled (paper): {reason}"),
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
            leg: PositionLeg::Primary,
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

    fn hedge_exec() -> PaperExecutionConfig {
        PaperExecutionConfig {
            hedge: HedgeRule {
                enabled: true,
                trigger_pct: 0.5,
                ratio: 0.5,
                stop_pct: 1.0,
                target_pct: 1.5,
            },
            ..PaperExecutionConfig::default()
        }
    }

    #[test]
    fn hedge_is_disabled_by_default() {
        let mut pf = Portfolio::new(10_000.0);
        let cfg = active_config();
        let exec = PaperExecutionConfig::default();
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 1),
            &bar(100.0, 10),
            1,
        );
        assert_eq!(out.status, ExecutionStatus::Filled);
        let hedge = manage_hedge_leg(&mut pf, &cfg, &exec, "bot-1", "BTCUSDT", &bar(99.0, 20), 2);
        assert_eq!(hedge.status, ExecutionStatus::NoAction);
        assert!(pf.hedge_for("BTCUSDT").is_none());
    }

    #[test]
    fn hedge_opens_after_adverse_excursion() {
        let mut pf = Portfolio::new(10_000.0);
        let cfg = active_config();
        let exec = hedge_exec();
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 1),
            &bar(100.0, 10),
            1,
        );
        let primary = out.opened.expect("primary opened");

        // The hedge may not open on the bar that opened the primary.
        let same_bar = manage_hedge_leg(&mut pf, &cfg, &exec, "bot-1", "BTCUSDT", &bar(99.4, 10), 1);
        assert_eq!(same_bar.status, ExecutionStatus::NoAction);

        let next = manage_hedge_leg(&mut pf, &cfg, &exec, "bot-1", "BTCUSDT", &bar(99.4, 20), 2);
        assert_eq!(next.status, ExecutionStatus::Filled, "{}", next.reason);
        let hedge = pf.hedge_for("BTCUSDT").expect("hedge leg open");
        assert_eq!(hedge.side, PositionSide::Short);
        assert_eq!(hedge.leg, PositionLeg::Hedge);
        assert!(hedge.stop_loss > hedge.entry_price);
        assert!(hedge.take_profit < hedge.entry_price);
        let primary_notional = primary.quantity * primary.entry_price;
        assert!(hedge.quantity * hedge.entry_price <= primary_notional * 0.5 + 1e-6);
        assert_eq!(pf.primary_open_count(), 1);
        assert_eq!(pf.open_count(), 2);
        assert_eq!(next.orders.len(), 1);
        assert_eq!(next.orders[0].leg, PositionLeg::Hedge);
    }

    #[test]
    fn hedge_closes_when_primary_is_gone() {
        let mut pf = Portfolio::new(10_000.0);
        let cfg = active_config();
        let exec = hedge_exec();
        execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 1),
            &bar(100.0, 10),
            1,
        );
        let opened = manage_hedge_leg(&mut pf, &cfg, &exec, "bot-1", "BTCUSDT", &bar(99.4, 20), 2);
        assert_eq!(opened.status, ExecutionStatus::Filled, "{}", opened.reason);

        // Primary stops out on the next bar.
        let mut stop_bar = bar(98.5, 30);
        stop_bar.open = 99.0;
        stop_bar.high = 99.1;
        stop_bar.low = 98.4;
        let closed = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Wait, 3),
            &stop_bar,
            3,
        );
        assert_eq!(closed.status, ExecutionStatus::Filled, "{}", closed.reason);
        assert!(pf.position_for("BTCUSDT").is_none());

        let hedge_out = manage_hedge_leg(&mut pf, &cfg, &exec, "bot-1", "BTCUSDT", &stop_bar, 3);
        assert_eq!(hedge_out.status, ExecutionStatus::Filled, "{}", hedge_out.reason);
        let trade = hedge_out.closed.expect("hedge closed");
        assert_eq!(trade.leg, PositionLeg::Hedge);
        assert_eq!(trade.exit_reason, "primary_closed");
        assert!(
            trade.realized_pnl > 0.0,
            "hedge must offset the adverse move, got {}",
            trade.realized_pnl
        );
        assert_eq!(pf.open_count(), 0);
    }

    #[test]
    fn hedge_exits_on_its_own_target_and_never_repeats() {
        let mut pf = Portfolio::new(10_000.0);
        let cfg = active_config();
        let exec = hedge_exec();
        execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 1),
            &bar(100.0, 10),
            1,
        );
        let opened = manage_hedge_leg(&mut pf, &cfg, &exec, "bot-1", "BTCUSDT", &bar(99.4, 20), 2);
        let hedge = opened.opened.expect("hedge opened");

        let mut deep = bar(97.8, 30);
        deep.open = 99.0;
        deep.high = 99.05;
        deep.low = 97.5;
        let hedge_out = manage_hedge_leg(&mut pf, &cfg, &exec, "bot-1", "BTCUSDT", &deep, 3);
        assert_eq!(hedge_out.status, ExecutionStatus::Filled, "{}", hedge_out.reason);
        let trade = hedge_out.closed.expect("hedge closed");
        assert_eq!(trade.exit_reason, "hedge_take_profit");
        assert!((trade.exit_price - hedge.take_profit).abs() < 1e-9);
        assert!(trade.realized_pnl > 0.0);
        // The primary is untouched by the hedge exit.
        assert!(pf.position_for("BTCUSDT").is_some());

        // One hedge leg per primary position: the trigger is still armed but
        // the idempotency key for this primary is already used.
        let again = manage_hedge_leg(&mut pf, &cfg, &exec, "bot-1", "BTCUSDT", &bar(99.0, 40), 4);
        assert_eq!(again.status, ExecutionStatus::NoAction);
        assert!(again.reason.contains("duplicate"), "{}", again.reason);
        assert!(pf.hedge_for("BTCUSDT").is_none());
    }

    #[test]
    fn hedge_requires_active_paper_bot() {
        let mut pf = Portfolio::new(10_000.0);
        let mut cfg = active_config();
        let exec = hedge_exec();
        execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 1),
            &bar(100.0, 10),
            1,
        );
        cfg.status = BotStatus::Paused;
        let out = manage_hedge_leg(&mut pf, &cfg, &exec, "bot-1", "BTCUSDT", &bar(99.4, 20), 2);
        assert_eq!(out.status, ExecutionStatus::Blocked);
        assert!(pf.hedge_for("BTCUSDT").is_none());
    }

    #[test]
    fn orphan_hedge_blocks_new_primary_entry() {
        let mut pf = Portfolio::new(10_000.0);
        let cfg = active_config();
        let exec = hedge_exec();
        pf.open_position(OpenPosition {
            symbol: "BTCUSDT".into(),
            side: PositionSide::Short,
            quantity: 1.0,
            entry_price: 100.0,
            stop_loss: 101.0,
            take_profit: 98.0,
            entry_fee: 0.0,
            opened_at_ns: 1,
            leg: PositionLeg::Hedge,
        });
        let out = execute_paper_decision(
            &mut pf,
            &cfg,
            &exec,
            "bot-1",
            &decision("BTCUSDT", TradeDecision::Buy, 2),
            &bar(100.0, 20),
            2,
        );
        assert_eq!(out.status, ExecutionStatus::Blocked);
        assert!(out.reason.contains("hedge"), "{}", out.reason);
    }
}
