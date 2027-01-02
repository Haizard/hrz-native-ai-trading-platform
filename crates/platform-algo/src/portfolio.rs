//! Platform-owned paper portfolio state and PnL accounting.
//!
//! This is isolated from user bots (`db::bots`): it tracks only positions and
//! realized PnL that belong to a `platform_algo_bots` row.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

/// Nanoseconds in one UTC day.
pub const NANOS_PER_DAY: i64 = 86_400 * 1_000_000_000;

/// Side of an open platform position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionSide {
    /// Long position.
    Long,
    /// Short position.
    Short,
}

impl PositionSide {
    /// Stable lowercase label for persistence and audit.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Long => "long",
            Self::Short => "short",
        }
    }
}

/// Which leg of a symbol's exposure a position represents.
///
/// A symbol normally carries exactly one primary position. When the
/// deterministic hedge rule is enabled the paper executor may add a second,
/// opposite-side hedge leg that offsets part of the primary exposure. Both
/// legs are tracked separately so PnL, stops and targets stay unambiguous.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PositionLeg {
    /// The directional position opened from a master decision.
    #[default]
    Primary,
    /// The offsetting leg opened by the deterministic hedge rule.
    Hedge,
}

impl PositionLeg {
    /// Stable lowercase label for persistence and audit.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Hedge => "hedge",
        }
    }

    /// Parse a stored label. Anything unknown is treated as a primary leg so
    /// rows written before legs existed keep their original meaning.
    #[must_use]
    pub fn from_label(value: &str) -> Self {
        if value.trim().eq_ignore_ascii_case("hedge") {
            Self::Hedge
        } else {
            Self::Primary
        }
    }
}

/// An open paper position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenPosition {
    /// Symbol.
    pub symbol: String,
    /// Position side.
    pub side: PositionSide,
    /// Base-asset quantity.
    pub quantity: f64,
    /// Entry fill price.
    pub entry_price: f64,
    /// Stop-loss price.
    pub stop_loss: f64,
    /// Take-profit price.
    pub take_profit: f64,
    /// Fee paid on entry.
    pub entry_fee: f64,
    /// Open timestamp, unix ns.
    pub opened_at_ns: i64,
    /// Which leg of the symbol's exposure this position is.
    #[serde(default)]
    pub leg: PositionLeg,
}

/// A closed paper trade with realized PnL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClosedTrade {
    /// Symbol.
    pub symbol: String,
    /// Position side.
    pub side: PositionSide,
    /// Base-asset quantity.
    pub quantity: f64,
    /// Entry fill price.
    pub entry_price: f64,
    /// Exit fill price.
    pub exit_price: f64,
    /// Total fees (entry + exit).
    pub fees: f64,
    /// Net realized PnL after fees (quote currency).
    pub realized_pnl: f64,
    /// Open timestamp, unix ns.
    pub opened_at_ns: i64,
    /// Close timestamp, unix ns.
    pub closed_at_ns: i64,
    /// Why the position closed (stop_loss, take_profit, opposite_signal, ...).
    pub exit_reason: String,
    /// Which leg this trade closed.
    #[serde(default)]
    pub leg: PositionLeg,
}

/// UTC day index for a timestamp in nanoseconds.
#[must_use]
pub fn utc_day_index(now_ns: i64) -> i64 {
    now_ns.div_euclid(NANOS_PER_DAY)
}

/// Start of the UTC day containing `now_ns`, in unix nanoseconds.
#[must_use]
pub fn utc_day_start_ns(now_ns: i64) -> i64 {
    utc_day_index(now_ns) * NANOS_PER_DAY
}

/// In-memory portfolio used by the paper executor and tests.
#[derive(Debug, Clone, Default)]
pub struct Portfolio {
    capital: f64,
    open_positions: Vec<OpenPosition>,
    closed_trades: Vec<ClosedTrade>,
    realized_pnl_offset: f64,
    realized_pnl_today_offset: f64,
    last_trade_at_ns: HashMap<String, i64>,
    processed_order_ids: HashSet<String>,
}

impl Portfolio {
    /// Create a fresh portfolio with starting capital.
    #[must_use]
    pub fn new(capital: f64) -> Self {
        Self {
            capital,
            ..Self::default()
        }
    }

    /// Seed a portfolio from persisted state.
    ///
    /// `realized_pnl_total` and `realized_pnl_today` come from previously closed
    /// platform positions so freshly computed equity and risk limits match the
    /// database ledger.
    #[must_use]
    pub fn from_persisted(
        capital: f64,
        open_positions: Vec<OpenPosition>,
        realized_pnl_total: f64,
        realized_pnl_today: f64,
        last_trade_at_ns: HashMap<String, i64>,
        processed_order_ids: HashSet<String>,
    ) -> Self {
        Self {
            capital,
            open_positions,
            closed_trades: Vec::new(),
            realized_pnl_offset: realized_pnl_total,
            realized_pnl_today_offset: realized_pnl_today,
            last_trade_at_ns,
            processed_order_ids,
        }
    }

    /// Starting capital allocated to the platform bot.
    #[must_use]
    pub fn capital(&self) -> f64 {
        self.capital
    }

    /// Open positions.
    #[must_use]
    pub fn open_positions(&self) -> &[OpenPosition] {
        &self.open_positions
    }

    /// Closed trades created in this process.
    #[must_use]
    pub fn closed_trades(&self) -> &[ClosedTrade] {
        &self.closed_trades
    }

    /// Number of open positions.
    #[must_use]
    pub fn open_count(&self) -> usize {
        self.open_positions.len()
    }

    /// Find the open primary position for a symbol.
    #[must_use]
    pub fn position_for(&self, symbol: &str) -> Option<&OpenPosition> {
        self.position_for_leg(symbol, PositionLeg::Primary)
    }

    /// Find the open hedge leg for a symbol.
    #[must_use]
    pub fn hedge_for(&self, symbol: &str) -> Option<&OpenPosition> {
        self.position_for_leg(symbol, PositionLeg::Hedge)
    }

    /// Find the open position for one symbol and leg.
    #[must_use]
    pub fn position_for_leg(&self, symbol: &str, leg: PositionLeg) -> Option<&OpenPosition> {
        self.open_positions
            .iter()
            .find(|p| p.leg == leg && p.symbol.eq_ignore_ascii_case(symbol))
    }

    /// Number of open primary positions; hedge legs are not counted because
    /// they reduce exposure rather than add a new directional bet.
    #[must_use]
    pub fn primary_open_count(&self) -> usize {
        self.open_positions
            .iter()
            .filter(|p| p.leg == PositionLeg::Primary)
            .count()
    }

    /// Total realized PnL (persisted offset + closes in this process).
    #[must_use]
    pub fn realized_pnl(&self) -> f64 {
        self.realized_pnl_offset
            + self
                .closed_trades
                .iter()
                .map(|t| t.realized_pnl)
                .sum::<f64>()
    }

    /// Realized PnL for the UTC day containing `now_ns`.
    #[must_use]
    pub fn realized_pnl_today(&self, now_ns: i64) -> f64 {
        let day = utc_day_index(now_ns);
        self.realized_pnl_today_offset
            + self
                .closed_trades
                .iter()
                .filter(|t| utc_day_index(t.closed_at_ns) == day)
                .map(|t| t.realized_pnl)
                .sum::<f64>()
    }

    /// Unrealized PnL using last prices (positions without a price are flat).
    #[must_use]
    pub fn unrealized_pnl(&self, last_prices: &HashMap<String, f64>) -> f64 {
        self.open_positions
            .iter()
            .map(|p| {
                let Some(price) = last_prices
                    .get(&p.symbol)
                    .or_else(|| {
                        last_prices
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case(&p.symbol))
                            .map(|(_, v)| v)
                    })
                else {
                    return 0.0;
                };
                match p.side {
                    PositionSide::Long => (price - p.entry_price) * p.quantity,
                    PositionSide::Short => (p.entry_price - price) * p.quantity,
                }
            })
            .sum()
    }

    /// Equity = capital + realized PnL + unrealized PnL.
    #[must_use]
    pub fn equity(&self, last_prices: &HashMap<String, f64>) -> f64 {
        self.capital + self.realized_pnl() + self.unrealized_pnl(last_prices)
    }

    /// Last recorded trade activity timestamp for a symbol.
    #[must_use]
    pub fn last_trade_at(&self, symbol: &str) -> Option<i64> {
        self.last_trade_at_ns.get(symbol).copied().or_else(|| {
            self.last_trade_at_ns
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(symbol))
                .map(|(_, v)| *v)
        })
    }

    /// Record trade activity timestamp for cooldown accounting.
    pub fn record_trade_time(&mut self, symbol: &str, at_ns: i64) {
        self.last_trade_at_ns.insert(symbol.to_string(), at_ns);
    }

    /// Whether an order idempotency key was already processed.
    #[must_use]
    pub fn has_processed_order(&self, client_order_id: &str) -> bool {
        self.processed_order_ids.contains(client_order_id)
    }

    /// Mark an order idempotency key processed.
    pub fn mark_order_processed(&mut self, client_order_id: &str) {
        self.processed_order_ids
            .insert(client_order_id.to_string());
    }

    /// Add an open position.
    pub fn open_position(&mut self, position: OpenPosition) {
        self.open_positions.push(position);
    }

    /// Close the open primary position for a symbol at `exit_price`.
    pub fn close_position(
        &mut self,
        symbol: &str,
        exit_price: f64,
        exit_fee: f64,
        closed_at_ns: i64,
        exit_reason: impl Into<String>,
    ) -> Option<ClosedTrade> {
        self.close_leg(
            symbol,
            PositionLeg::Primary,
            exit_price,
            exit_fee,
            closed_at_ns,
            exit_reason,
        )
    }

    /// Close every open leg of a symbol at the same price.
    ///
    /// Used when a symbol is liquidated as a whole (backtest end, manual
    /// flatten) so no leg can be left behind.
    pub fn close_symbol_at(
        &mut self,
        symbol: &str,
        exit_price: f64,
        exit_fee: f64,
        closed_at_ns: i64,
        exit_reason: impl Into<String>,
    ) -> Vec<ClosedTrade> {
        let reason = exit_reason.into();
        let mut closed = Vec::new();
        for leg in [PositionLeg::Primary, PositionLeg::Hedge] {
            if let Some(trade) = self.close_leg(
                symbol,
                leg,
                exit_price,
                exit_fee,
                closed_at_ns,
                reason.clone(),
            ) {
                closed.push(trade);
            }
        }
        closed
    }

    /// Close one leg of a symbol at `exit_price` and return the realized trade.
    ///
    /// `exit_fee` is subtracted from gross PnL together with the entry fee
    /// stored on the open position.
    pub fn close_leg(
        &mut self,
        symbol: &str,
        leg: PositionLeg,
        exit_price: f64,
        exit_fee: f64,
        closed_at_ns: i64,
        exit_reason: impl Into<String>,
    ) -> Option<ClosedTrade> {
        let index = self
            .open_positions
            .iter()
            .position(|p| p.leg == leg && p.symbol.eq_ignore_ascii_case(symbol))?;
        let position = self.open_positions.remove(index);
        let gross = match position.side {
            PositionSide::Long => (exit_price - position.entry_price) * position.quantity,
            PositionSide::Short => (position.entry_price - exit_price) * position.quantity,
        };
        let fees = position.entry_fee + exit_fee;
        let trade = ClosedTrade {
            symbol: position.symbol.clone(),
            side: position.side,
            quantity: position.quantity,
            entry_price: position.entry_price,
            exit_price,
            fees,
            realized_pnl: gross - fees,
            opened_at_ns: position.opened_at_ns,
            closed_at_ns,
            exit_reason: exit_reason.into(),
            leg: position.leg,
        };
        self.closed_trades.push(trade.clone());
        self.record_trade_time(&position.symbol, closed_at_ns);
        Some(trade)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long_position() -> OpenPosition {
        OpenPosition {
            symbol: "BTCUSDT".into(),
            side: PositionSide::Long,
            quantity: 2.0,
            entry_price: 100.0,
            stop_loss: 98.0,
            take_profit: 104.0,
            entry_fee: 0.8,
            opened_at_ns: 1,
            leg: PositionLeg::Primary,
        }
    }

    #[test]
    fn long_pnl_net_of_fees() {
        let mut portfolio = Portfolio::new(1000.0);
        portfolio.open_position(long_position());
        // exit notional 210, fee 1.05 => gross 10 - fees(0.8+1.05) = 8.15
        let trade = portfolio
            .close_position("BTCUSDT", 105.0, 1.05, 10, "take_profit")
            .expect("position closed");
        assert!((trade.realized_pnl - 8.15).abs() < 1e-9);
        assert!((portfolio.realized_pnl() - 8.15).abs() < 1e-9);
        assert_eq!(portfolio.open_count(), 0);
        assert_eq!(portfolio.last_trade_at("BTCUSDT"), Some(10));
    }

    #[test]
    fn short_pnl_and_equity_accounting() {
        let mut portfolio = Portfolio::new(1000.0);
        portfolio.open_position(OpenPosition {
            symbol: "ETHUSDT".into(),
            side: PositionSide::Short,
            quantity: 1.0,
            entry_price: 100.0,
            stop_loss: 102.0,
            take_profit: 96.0,
            entry_fee: 0.5,
            opened_at_ns: 1,
            leg: PositionLeg::Primary,
        });
        let mut prices = HashMap::new();
        prices.insert("ETHUSDT".to_string(), 98.0);
        assert!((portfolio.unrealized_pnl(&prices) - 2.0).abs() < 1e-9);
        assert!((portfolio.equity(&prices) - 1002.0).abs() < 1e-9);

        let trade = portfolio
            .close_position("ETHUSDT", 96.0, 0.4, 5, "take_profit")
            .expect("position closed");
        // gross 4.0 - fees 0.9 = 3.1
        assert!((trade.realized_pnl - 3.1).abs() < 1e-9);
        assert!((portfolio.equity(&HashMap::new()) - 1003.1).abs() < 1e-9);
    }

    #[test]
    fn realized_today_respects_utc_day() {
        let day1 = utc_day_start_ns(10 * NANOS_PER_DAY) + 100;
        let day2 = utc_day_start_ns(11 * NANOS_PER_DAY) + 100;
        let mut portfolio = Portfolio::new(1000.0);
        portfolio.open_position(long_position());
        portfolio
            .close_position("BTCUSDT", 101.0, 0.0, day1, "x")
            .unwrap();
        assert!((portfolio.realized_pnl_today(day1) - 2.0 + 0.8).abs() < 1e-9);
        assert_eq!(portfolio.realized_pnl_today(day2), 0.0);
    }
}
