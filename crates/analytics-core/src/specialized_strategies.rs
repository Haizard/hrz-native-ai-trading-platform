//! Deterministic specialized strategy profiles.
//!
//! These modules describe instrument-specific strategy contracts and setup
//! geometry. They do not replace independent strategy validation or fit models.

use serde::{Deserialize, Serialize};

use crate::multiscale::MultiTimeframeObservation;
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

/// Select the platform's existing specialized profile for a recognized
/// instrument family; unknown symbols have no automatic profile.
#[must_use]
pub fn strategy_for_symbol(symbol: &str) -> Option<SpecializedStrategy> {
    let symbol = symbol.to_ascii_uppercase();
    if symbol.contains("BOOM") || symbol.contains("CRASH") {
        Some(SpecializedStrategy::BoomCrash)
    } else if symbol.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().contains("VOLATILITY70") || symbol.contains("1HZ70V") {
        Some(SpecializedStrategy::Msnr)
    } else if symbol.contains("XAU") || symbol.contains("GOLD") {
        Some(SpecializedStrategy::CandleRangeTheory)
    } else {
        None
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

/// One specialized-strategy result on a single timeframe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpecializedFrameResult {
    /// Resolution analyzed.
    pub timeframe: Timeframe,
    /// Candidate on this frame, if the deterministic profile found one.
    pub setup: Option<SpecializedSetup>,
}

/// Top-down interpretation of specialized candidates across a timeframe ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecializedLadderStatus {
    /// The finest timeframe did not produce a candidate.
    NoFinestTimeframeSetup,
    /// At least one higher-timeframe candidate opposes the finest candidate.
    HigherTimeframeConflict,
    /// A higher timeframe produced a candidate in the same direction.
    HigherTimeframeConfirmed,
    /// A finest-frame candidate exists, but higher frames produced no candidate.
    NoHigherTimeframeSignal,
}

/// Per-frame specialized results plus a transparent higher-timeframe check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpecializedLadderReport {
    /// Strategy profile applied consistently to every frame.
    pub strategy: SpecializedStrategy,
    /// Results ordered coarsest to finest.
    pub frames: Vec<SpecializedFrameResult>,
    /// Candidate from the finest timeframe, if present.
    pub finest_setup: Option<SpecializedSetup>,
    /// Whether a higher-timeframe candidate opposes the finest candidate.
    pub higher_timeframe_conflict: bool,
    /// Summary of the top-down specialized-signal comparison.
    pub status: SpecializedLadderStatus,
}

/// Run one specialized profile on every completed frame in a top-down
/// observation. The finest-frame setup remains the candidate; higher frames
/// can confirm it or flag a conflict but never rewrite its geometry.
#[must_use]
pub fn analyze_specialized_ladder(
    observation: &MultiTimeframeObservation,
    strategy: SpecializedStrategy,
) -> SpecializedLadderReport {
    let frames: Vec<_> = observation
        .frames
        .iter()
        .map(|frame| SpecializedFrameResult {
            timeframe: frame.timeframe,
            setup: setup_for_frame(frame.completed(), frame.timeframe, strategy),
        })
        .collect();
    let finest_setup = frames.last().and_then(|frame| frame.setup.clone());
    let higher_timeframe_conflict = finest_setup.as_ref().is_some_and(|finest| {
        frames
            .iter()
            .take(frames.len().saturating_sub(1))
            .filter_map(|frame| frame.setup.as_ref())
            .any(|higher| higher.direction_bias.signum() != finest.direction_bias.signum())
    });
    let has_higher_confirmation = finest_setup.as_ref().is_some_and(|finest| {
        frames
            .iter()
            .take(frames.len().saturating_sub(1))
            .filter_map(|frame| frame.setup.as_ref())
            .any(|higher| higher.direction_bias.signum() == finest.direction_bias.signum())
    });
    let status = match (
        &finest_setup,
        higher_timeframe_conflict,
        has_higher_confirmation,
    ) {
        (None, _, _) => SpecializedLadderStatus::NoFinestTimeframeSetup,
        (Some(_), true, _) => SpecializedLadderStatus::HigherTimeframeConflict,
        (Some(_), false, true) => SpecializedLadderStatus::HigherTimeframeConfirmed,
        (Some(_), false, false) => SpecializedLadderStatus::NoHigherTimeframeSignal,
    };

    SpecializedLadderReport {
        strategy,
        frames,
        finest_setup,
        higher_timeframe_conflict,
        status,
    }
}

fn setup_for_frame(
    candles: &[Candle],
    timeframe: Timeframe,
    strategy: SpecializedStrategy,
) -> Option<SpecializedSetup> {
    match strategy {
        SpecializedStrategy::CandleRangeTheory => candle_range_theory(candles),
        SpecializedStrategy::Msnr => msnr(candles),
        SpecializedStrategy::BoomCrash => boom_crash(candles, timeframe),
    }
}

/// CRT uses a candle range and interaction across its lower boundary.
#[must_use]
pub fn candle_range_theory(candles: &[Candle]) -> Option<SpecializedSetup> {
    if candles.len() < 3 {
        return None;
    }
    let range = candles.last()?;
    let low = candles
        .iter()
        .rev()
        .take(8)
        .map(|c| c.low)
        .fold(f64::INFINITY, f64::min);
    let high = candles
        .iter()
        .rev()
        .take(8)
        .map(|c| c.high)
        .fold(f64::NEG_INFINITY, f64::max);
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
        reasons: vec![format!(
            "range {low:.6}..{high:.6}; latest close {} midpoint",
            if direction > 0.0 { "above" } else { "below" }
        )],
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
    let high = window
        .iter()
        .map(|c| c.high)
        .fold(f64::NEG_INFINITY, f64::max);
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
        reasons: vec![format!(
            "{timeframe}: jump magnitude {magnitude:.6} exceeded 2.5x baseline {baseline:.6}"
        )],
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

    fn breakout_series(timeframe: Timeframe, last_close: f64) -> Vec<Candle> {
        let mut candles = (0..21)
            .map(|index| Candle {
                symbol: "TEST".to_string(),
                timeframe,
                open_time: index as i64 * timeframe.nanos(),
                open: 100.0,
                high: 101.0,
                low: 99.0,
                close: 100.0,
                volume: 10.0,
                buy_volume: 6.0,
                sell_volume: 4.0,
            })
            .collect::<Vec<_>>();
        candles.push(Candle {
            symbol: "TEST".to_string(),
            timeframe,
            open_time: 21 * timeframe.nanos(),
            open: last_close,
            high: last_close + 1.0,
            low: last_close - 1.0,
            close: last_close,
            volume: 10.0,
            buy_volume: 6.0,
            sell_volume: 4.0,
        });
        candles
    }

    #[test]
    fn crt_marks_above_range_as_bullish() {
        let candles: Vec<_> = (0..10).map(|i| candle(i, 100.0 + i as f64)).collect();
        let setup = candle_range_theory(&candles).unwrap();
        assert!(setup.direction_bias > 0.0);
    }

    #[test]
    fn instrument_family_selects_only_a_supported_specialized_profile() {
        assert_eq!(
            strategy_for_symbol("BOOM1000"),
            Some(SpecializedStrategy::BoomCrash)
        );
        assert_eq!(
            strategy_for_symbol("XAUUSD"),
            Some(SpecializedStrategy::CandleRangeTheory)
        );
        assert_eq!(
            strategy_for_symbol("Volatility 70 Index"),
            Some(SpecializedStrategy::Msnr)
        );
        assert_eq!(strategy_for_symbol("BTCUSDT"), None);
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
        assert_eq!(
            boom_crash(&jump, Timeframe::M1).unwrap().direction_bias,
            1.0
        );
    }

    #[test]
    fn specialized_ladder_reports_higher_timeframe_conflicts() {
        let series = vec![
            (Timeframe::M5, breakout_series(Timeframe::M5, 105.0)),
            (Timeframe::H1, breakout_series(Timeframe::H1, 95.0)),
        ];
        let decision = 22 * Timeframe::H1.nanos();
        let observation =
            MultiTimeframeObservation::from_series("TEST", decision, series, "test", 2).unwrap();

        let report = analyze_specialized_ladder(&observation, SpecializedStrategy::Msnr);

        assert_eq!(
            report
                .frames
                .iter()
                .map(|frame| frame.timeframe)
                .collect::<Vec<_>>(),
            vec![Timeframe::H1, Timeframe::M5]
        );
        assert!(report.finest_setup.as_ref().unwrap().direction_bias > 0.0);
        assert!(report.higher_timeframe_conflict);
        assert_eq!(
            report.status,
            SpecializedLadderStatus::HigherTimeframeConflict
        );
    }
}
