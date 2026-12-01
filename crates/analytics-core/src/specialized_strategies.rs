//! Deterministic specialized strategy profiles.
//!
//! These modules describe instrument-specific strategy contracts and setup
//! geometry. They do not replace independent strategy validation or fit models.

use serde::{Deserialize, Serialize};

use crate::types::{Candle, Timeframe};

/// Stable specialized strategy identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecializedStrategy {
    /// Candle Range Theory-style range interaction.
    CandleRangeTheory,
    /// MSNR-style market structure and range methodology.
    Msnr,
    /// Boom/Crash jump and reversal methodology.
    BoomCrash,
}

impl SpecializedStrategy {
    /// Human-readable strategy identifier.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::CandleRangeTheory => "candle_range_theory",
            Self::Msnr => "msnr",
            Self::BoomCrash => "boom_crash",
        }
    }
}

/// One deterministic setup candidate from a specialized profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpecializedSetup {
    /// Strategy that produced the setup.
    pub strategy: SpecializedStrategy,
    /// Directional interpretation: positive is bullish, negative bearish.
    pub direction_bias: f64,
    /// Entry low.
    pub entry_low: f64,
    /// Entry high.
    pub entry_high: f64,
    /// Invalidation price.
    pub invalidation: f64,
    /// Traceable reason lines.
    pub reasons: Vec<String>,
}

/// CRT uses a candle range and interaction across its lower boundary.
#[must_use]
pub fn candle_range_theory(candles: &[Candle]) -> Option<SpecializedSetup> {
    if candles.len() < 3 {
        return None;
    }
    let range = candles.last()?;
    let low = candles.iter().rev().take(8).map(|c| c.low).fold(f64::INFINITY, f64::min);
    let high = candles.iter().rev().take(8).map(|c| c.high).fold(f64::NEG_INFINITY, f64::max);
    if !low.is_finite() || !high.is_finite() || high <= low {
        return None;
    }
    let midpoint = (low + high) / 2.0;
    let direction = if range.close > midpoint { 1.0 } else { -1.0 };
    Some(SpecializedSetup {
        strategy: SpecializedStrategy::CandleRangeTheory,
        direction_bias: direction,
        entry_low: if direction > 0.0 { low } else { midpoint },
        entry_high: if direction > 0.0 { midpoint } else { high },
        invalidation: if direction > 0.0 { low } else { high },
        reasons: vec![format!("range {low:.6}..{high:.6}; latest close {} midpoint", if direction > 0.0 { "above" } else { "below" })],
    })
}

/// MSNR setup: a latest close breaking a recent range indicates continuation.
#[must_use]
pub fn msnr(candles: &[Candle]) -> Option<SpecializedSetup> {
    if candles.len() < 21 {
        return None;
    }
    let last = candles.last()?;
    let window = &candles[candles.len() - 21..candles.len() - 1];
    let low = window.iter().map(|c| c.low).fold(f64::INFINITY, f64::min);
    let high = window.iter().map(|c| c.high).fold(f64::NEG_INFINITY, f64::max);
    if high <= low {
        return None;
    }
    if last.close > high {
        Some(SpecializedSetup {
            strategy: SpecializedStrategy::Msnr,
            direction_bias: 1.0,
            entry_low: high,
            entry_high: last.close,
            invalidation: low,
            reasons: vec![format!("close broke range high {high:.6}")],
        })
    } else if last.close < low {
        Some(SpecializedSetup {
            strategy: SpecializedStrategy::Msnr,
            direction_bias: -1.0,
            entry_low: last.close,
            entry_high: low,
            invalidation: high,
            reasons: vec![format!("close broke range low {low:.6}")],
        })
    } else {
        None
    }
}

/// Boom/Crash setup: large candle displacements become event-conditioned candidates.
#[must_use]
pub fn boom_crash(candles: &[Candle], timeframe: Timeframe) -> Option<SpecializedSetup> {
    if candles.len() < 30 {
        return None;
    }
    let last = candles.last()?;
    if last.open <= 0.0 {
        return None;
    }
    let magnitude = ((last.close / last.open).ln()).abs();
    let baseline: f64 = candles[..candles.len().saturating_sub(1)]
        .windows(2)
        .filter(|pair| pair[0].close > 0.0)
        .map(|pair| ((pair[1].close / pair[0].close).ln()).abs())
        .sum::<f64>()
        / (candles.len().saturating_sub(2).max(1) as f64);
    let qualifies = if baseline > f64::EPSILON {
        magnitude > baseline * 2.5
    } else {
        magnitude > 0.02
    };
    if !qualifies || !magnitude.is_finite() {
        return None;
    }
    let direction = if last.close > last.open { 1.0 } else { -1.0 };
    Some(SpecializedSetup {
        strategy: SpecializedStrategy::BoomCrash,
        direction_bias: direction,
        entry_low: last.low,
        entry_high: last.high,
        invalidation: if direction > 0.0 { last.low } else { last.high },
        reasons: vec![format!("{timeframe}: jump magnitude {magnitude:.6} exceeded 2.5x baseline {baseline:.6}")],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candle(i: usize, close: f64) -> Candle {
        Candle {
            symbol: "TEST".to_string(),
            timeframe: Timeframe::M5,
            open_time: i as i64 * 300_000_000_000,
            open: close - 0.5,
            high: close + 1.0,
            low: close - 1.0,
            close,
            volume: 10.0,
            buy_volume: 6.0,
            sell_volume: 4.0,
        }
    }

    #[test]
    fn crt_marks_above_range_as_bullish() {
        let candles: Vec<_> = (0..10).map(|i| candle(i, 100.0 + i as f64)).collect();
        let setup = candle_range_theory(&candles).unwrap();
        assert!(setup.direction_bias > 0.0);
    }

    #[test]
    fn msnr_requires_a_real_range_break() {
        let flat: Vec<_> = (0..30).map(|i| candle(i, 100.0)).collect();
        assert!(msnr(&flat).is_none());
        let mut break_out = flat;
        break_out.push(candle(30, 110.0));
        assert_eq!(msnr(&break_out).unwrap().direction_bias, 1.0);
    }

    #[test]
    fn boom_crash_requires_a_large_relative_move() {
        let calm: Vec<_> = (0..30).map(|i| candle(i, 100.0)).collect();
        assert!(boom_crash(&calm, Timeframe::M1).is_none());
        let mut jump = calm;
        jump.push(Candle {
            close: 120.0,
            open: 100.0,
            high: 121.0,
            low: 99.0,
            ..jump.last().unwrap().clone()
        });
        assert_eq!(boom_crash(&jump, Timeframe::M1).unwrap().direction_bias, 1.0);
    }
}
