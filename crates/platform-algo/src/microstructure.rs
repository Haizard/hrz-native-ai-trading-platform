//! Point-in-time execution research from observed L2 snapshots and trades.
//! Queue estimates assume displayed size is ahead of a newly posted order.
//! Hidden liquidity, cancellations and venue priority can invalidate that estimate.
use analytics_core::types::{OrderBookSnapshot, Trade};
use serde::{Deserialize, Serialize};

/// Descriptive microstructure estimates, with no order placement side effects.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicrostructureReport {
    /// Most recent spread in price units.
    pub spread: f64,
    /// Best-level displayed size imbalance in [-1,1].
    pub depth_imbalance: f64,
    /// Cumulative best-quote order-flow imbalance.
    pub order_flow_imbalance: f64,
    /// Mid-price change per unit of signed traded volume, estimated by OLS.
    pub kyle_lambda: Option<f64>,
    /// Displayed quantity ahead of a new order at the best bid or ask.
    pub estimated_bid_ahead: f64,
    /// Displayed quantity ahead of a new order at the best ask.
    pub estimated_ask_ahead: f64,
    /// Number of valid snapshots used.
    pub snapshots: usize,
}

/// Compute quote OFI and a trade/price impact regression using only past data.
#[must_use]
pub fn analyze_books(
    books: &[OrderBookSnapshot],
    trades: &[Trade],
    as_of_ns: i64,
) -> Option<MicrostructureReport> {
    let symbol = &books.last()?.symbol;
    let mut valid: Vec<_> = books
        .iter()
        .filter(|b| b.symbol == *symbol && b.timestamp <= as_of_ns)
        .filter_map(|b| {
            let (bid, ask) = (b.bids.first()?, b.asks.first()?);
            if !bid.price.is_finite()
                || !ask.price.is_finite()
                || !bid.quantity.is_finite()
                || !ask.quantity.is_finite()
                || bid.price <= 0.0
                || ask.price <= bid.price
                || bid.quantity <= 0.0
                || ask.quantity <= 0.0
            {
                return None;
            }
            Some((
                b.timestamp,
                bid.price,
                bid.quantity,
                ask.price,
                ask.quantity,
            ))
        })
        .collect();
    valid.sort_by_key(|b| b.0);
    valid.dedup_by_key(|b| b.0);
    if valid.len() < 2 {
        return None;
    }
    let mut ofi = 0.0;
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for w in valid.windows(2) {
        let (a, b) = (w[0], w[1]);
        let bid = if b.1 >= a.1 { b.2 } else { 0.0 } - if b.1 <= a.1 { a.2 } else { 0.0 };
        let ask = if b.3 <= a.3 { b.4 } else { 0.0 } - if b.3 >= a.3 { a.4 } else { 0.0 };
        ofi += bid - ask;
        let mut flow = 0.0;
        let mut count = 0;
        for t in trades.iter().filter(|t| {
            t.symbol == *symbol
                && t.timestamp > a.0
                && t.timestamp <= b.0
                && t.quantity.is_finite()
                && t.quantity > 0.0
        }) {
            flow += if t.is_buyer_maker {
                -t.quantity
            } else {
                t.quantity
            };
            count += 1;
        }
        if count > 0 {
            xs.push(flow);
            ys.push((b.1 + b.3 - a.1 - a.3) / 2.0);
        }
    }
    let kyle_lambda = if xs.len() >= 3 {
        let mx = xs.iter().sum::<f64>() / xs.len() as f64;
        let my = ys.iter().sum::<f64>() / ys.len() as f64;
        let var = xs.iter().map(|x| (x - mx).powi(2)).sum::<f64>();
        if var > f64::EPSILON {
            Some(
                xs.iter()
                    .zip(&ys)
                    .map(|(x, y)| (x - mx) * (y - my))
                    .sum::<f64>()
                    / var,
            )
        } else {
            None
        }
    } else {
        None
    };
    let last = valid.last()?;
    Some(MicrostructureReport {
        spread: last.3 - last.1,
        depth_imbalance: (last.2 - last.4) / (last.2 + last.4),
        order_flow_imbalance: ofi,
        kyle_lambda,
        estimated_bid_ahead: last.2,
        estimated_ask_ahead: last.4,
        snapshots: valid.len(),
    })
}

/// Conservative FIFO estimate after executions at the order's price.
/// Cancellations are ignored because L2 cannot identify their queue position.
#[must_use]
pub fn queue_ahead(displayed_ahead: f64, executed_at_price: f64) -> Option<f64> {
    if !displayed_ahead.is_finite()
        || !executed_at_price.is_finite()
        || displayed_ahead < 0.0
        || executed_at_price < 0.0
    {
        return None;
    }
    Some((displayed_ahead - executed_at_price).max(0.0))
}

/// Almgren–Chriss inventory trajectory for constant parameters and a fixed horizon.
/// Temporary impact and risk aversion determine the schedule. Permanent linear
/// impact contributes a schedule-independent cost under this model.
#[must_use]
pub fn almgren_chriss(
    inventory: f64,
    horizon: f64,
    steps: usize,
    volatility: f64,
    risk_aversion: f64,
    temporary_impact: f64,
) -> Option<Vec<f64>> {
    if ![
        inventory,
        horizon,
        volatility,
        risk_aversion,
        temporary_impact,
    ]
    .iter()
    .all(|v| v.is_finite())
        || horizon <= 0.0
        || steps == 0
        || steps > 100_000
        || volatility < 0.0
        || risk_aversion < 0.0
        || temporary_impact <= 0.0
    {
        return None;
    }
    let k = (risk_aversion / temporary_impact).sqrt() * volatility;
    if !k.is_finite() {
        return None;
    }
    let total = k * horizon;
    Some(
        (0..=steps)
            .map(|i| {
                let fraction = i as f64 / steps as f64;
                if total < 1e-8 {
                    inventory * (1.0 - fraction)
                } else {
                    // Stable sinh(total*(1-fraction))/sinh(total).
                    let remaining = total * (1.0 - fraction);
                    inventory
                        * ((remaining - total).exp() * (-(-2.0 * remaining).exp_m1())
                            / (-(-2.0 * total).exp_m1()))
                }
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use analytics_core::types::OrderBookLevel;
    fn book(t: i64, bid: f64, bid_qty: f64, ask: f64, ask_qty: f64) -> OrderBookSnapshot {
        OrderBookSnapshot {
            symbol: "BTCUSDT".into(),
            timestamp: t,
            bids: vec![OrderBookLevel {
                price: bid,
                quantity: bid_qty,
            }],
            asks: vec![OrderBookLevel {
                price: ask,
                quantity: ask_qty,
            }],
        }
    }
    #[test]
    fn quote_flow_excludes_future_and_tracks_size() {
        let books = vec![
            book(1, 99.0, 5.0, 101.0, 4.0),
            book(2, 99.0, 8.0, 101.0, 2.0),
            book(3, 100.0, 90.0, 102.0, 1.0),
        ];
        let r = analyze_books(&books, &[], 2).unwrap();
        assert_eq!(r.order_flow_imbalance, 5.0);
        assert_eq!(r.estimated_bid_ahead, 8.0);
        assert!(r.kyle_lambda.is_none());
    }
    #[test]
    fn execution_schedule_and_queue() {
        assert_eq!(queue_ahead(5.0, 8.0), Some(0.0));
        let linear = almgren_chriss(10.0, 1.0, 4, 1.0, 0.0, 1.0).unwrap();
        assert_eq!(linear, vec![10.0, 7.5, 5.0, 2.5, 0.0]);
        let risk = almgren_chriss(10.0, 1.0, 4, 1.0, 10.0, 1.0).unwrap();
        assert!(risk[1] < linear[1] && risk[4] == 0.0);
    }
}
