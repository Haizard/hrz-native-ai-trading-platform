//! Deterministic thesis generation for watched symbols.
//!
//! No LLM is involved. The Core Analytics scanner proposes a setup from
//! completed candles, the thesis stays **pending** until price reaches the
//! entry, and a pure price check settles it as triggered, invalidated, hit or
//! expired. The gateway owns persistence and scheduling; this crate owns the
//! arithmetic and the lifecycle rules.

use analytics_core::multiscale::MultiTimeframeObservation;
use analytics_core::opportunity_scanner::{scan_instrument, InstrumentProfile};
use analytics_core::types::{Candle, Timeframe};
use serde::{Deserialize, Serialize};

/// Lifecycle of an automatically generated setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoSetupStatus {
    /// Waiting for price to reach the entry zone.
    Pending,
    /// Price reached the entry; the setup is live but not yet resolved.
    Triggered,
    /// Price closed beyond the stop before the entry was reached.
    Invalidated,
    /// Price reached the target zone.
    TargetReached,
    /// The pending window elapsed without a tag.
    Expired,
}

/// A setup generated without AI, with an explicit pending window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoSetup {
    /// Instrument.
    pub symbol: String,
    /// Decision timeframe.
    pub timeframe: Timeframe,
    /// Direction.
    pub direction: String,
    /// Entry zone lower edge.
    pub entry_low: f64,
    /// Entry zone upper edge.
    pub entry_high: f64,
    /// Stop zone lower edge.
    pub stop_low: f64,
    /// Stop zone upper edge.
    pub stop_high: f64,
    /// Target zone lower edge.
    pub target_low: f64,
    /// Target zone upper edge.
    pub target_high: f64,
    /// Confidence from the scanner; a ranking score, not a probability.
    pub confidence: f64,
    /// Stages the deterministic scanner passed.
    pub evidence: Vec<String>,
    /// When the setup was generated, unix nanoseconds.
    pub generated_at_ns: i64,
    /// When the pending window ends, unix nanoseconds.
    pub expires_at_ns: i64,
    /// Current lifecycle state.
    pub status: AutoSetupStatus,
}

impl AutoSetup {
    /// Whether the setup is still usable.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(self.status, AutoSetupStatus::Pending | AutoSetupStatus::Triggered)
    }

    /// Advance the setup from a price observation.
    ///
    /// Resolution order matters: a stop hit wins before an entry tag, because
    /// a price that gaps through the zone is not a filled entry.
    pub fn observe_price(&mut self, price: f64, now_ns: i64) {
        if !self.is_active() {
            return;
        }
        if !price.is_finite() || price <= 0.0 {
            return;
        }
        let is_long = self.direction.eq_ignore_ascii_case("Bullish");
        let stop_hit = if is_long {
            price <= self.stop_high
        } else {
            price >= self.stop_low
        };
        if stop_hit {
            self.status = AutoSetupStatus::Invalidated;
            return;
        }
        let target_hit = if is_long {
            price >= self.target_low
        } else {
            price <= self.target_high
        };
        if target_hit && self.status == AutoSetupStatus::Triggered {
            self.status = AutoSetupStatus::TargetReached;
            return;
        }
        let entry_hit = price >= self.entry_low && price <= self.entry_high;
        if entry_hit && self.status == AutoSetupStatus::Pending {
            self.status = AutoSetupStatus::Triggered;
            return;
        }
        if now_ns > self.expires_at_ns && self.status == AutoSetupStatus::Pending {
            self.status = AutoSetupStatus::Expired;
        }
    }
}

/// Configuration for automatic thesis generation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutoThesisConfig {
    /// How long a pending entry remains valid, in minutes.
    pub wait_minutes: i64,
    /// Minimum scanner ranking score required to publish a setup.
    pub min_score: f64,
}

impl Default for AutoThesisConfig {
    fn default() -> Self {
        Self {
            wait_minutes: 20,
            min_score: 0.5,
        }
    }
}

/// Generate a pending setup from completed candles across a timeframe ladder.
///
/// `series` is keyed by timeframe and must contain the finest frame. When the
/// deterministic scanner refuses a candidate, this returns `None` rather than
/// inventing a trade — the watchlist must be allowed to find nothing.
#[must_use]
pub fn generate_setup(
    symbol: &str,
    series: &[(Timeframe, Vec<Candle>)],
    observed_at_ns: i64,
    config: &AutoThesisConfig,
) -> Option<AutoSetup> {
    let ladder: Vec<Timeframe> = series.iter().map(|(timeframe, _)| *timeframe).collect();
    if ladder.is_empty() {
        return None;
    }
    let observation = MultiTimeframeObservation::from_series(
        symbol,
        observed_at_ns,
        series.to_vec(),
        "auto-thesis",
        2,
    )
    .ok()?;
    let verdict = scan_instrument(
        &InstrumentProfile::new(symbol, ladder.clone()),
        &observation,
        "statistical",
    );
    if verdict.ranking_score < config.min_score {
        return None;
    }
    let setup = verdict.setup?;
    let expires = observed_at_ns.saturating_add(
        config.wait_minutes.clamp(1, 1440).saturating_mul(60_000_000_000),
    );
    Some(AutoSetup {
        symbol: symbol.to_string(),
        timeframe: setup.timeframe,
        direction: format!("{:?}", setup.direction),
        entry_low: setup.entry_low,
        entry_high: setup.entry_high,
        stop_low: setup.stop,
        stop_high: setup.stop,
        target_low: setup.targets.first().copied().unwrap_or(setup.entry_high),
        target_high: setup.targets.last().copied().unwrap_or(setup.entry_high),
        confidence: verdict.ranking_score,
        evidence: verdict.reasons,
        generated_at_ns: observed_at_ns,
        expires_at_ns: expires,
        status: AutoSetupStatus::Pending,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000_000_000;

    fn candles(timeframe: Timeframe, count: usize) -> Vec<Candle> {
        (0..count)
            .map(|index| {
                let close = 100.0 + index as f64 * 0.4 + (index % 5) as f64 * 0.1;
                let open = close - 0.3;
                Candle {
                    symbol: "BTCUSDT".to_string(),
                    timeframe,
                    open_time: index as i64 * timeframe.nanos(),
                    open,
                    high: close + 0.4,
                    low: open - 0.4,
                    close,
                    volume: 10.0,
                    buy_volume: 7.0,
                    sell_volume: 3.0,
                }
            })
            .collect()
    }

    fn series() -> Vec<(Timeframe, Vec<Candle>)> {
        let decision = 30 * 60 * MIN;
        let count = |tf: Timeframe| ((decision / tf.nanos()) as usize).max(2);
        vec![
            (Timeframe::H1, candles(Timeframe::H1, count(Timeframe::H1))),
            (Timeframe::M15, candles(Timeframe::M15, count(Timeframe::M15))),
            (Timeframe::M5, candles(Timeframe::M5, count(Timeframe::M5))),
        ]
    }

    #[test]
    fn a_pending_setup_waits_for_the_entry() {
        let mut setup = generate_setup("BTCUSDT", &series(), 30 * 60 * 60_000_000_000, &AutoThesisConfig::default()).unwrap();
        assert_eq!(setup.status, AutoSetupStatus::Pending);
        assert!(setup.expires_at_ns > setup.generated_at_ns);
        setup.observe_price((setup.stop_high + setup.entry_low) / 2.0, setup.generated_at_ns + 1);
        assert_eq!(setup.status, AutoSetupStatus::Pending);
        setup.observe_price((setup.entry_low + setup.entry_high) / 2.0, setup.generated_at_ns + 2);
        assert_eq!(setup.status, AutoSetupStatus::Triggered);
    }

    #[test]
    fn a_stop_hit_invalidates_and_expiry_closes_a_pending_setup() {
        let mut setup = generate_setup("BTCUSDT", &series(), 30 * 60 * 60_000_000_000, &AutoThesisConfig::default()).unwrap();
        setup.observe_price(setup.stop_low - 0.01, setup.generated_at_ns + 1);
        assert_eq!(setup.status, AutoSetupStatus::Invalidated);

        let mut other = generate_setup("BTCUSDT", &series(), 30 * 60 * 60_000_000_000, &AutoThesisConfig::default()).unwrap();
        other.observe_price((other.stop_high + other.entry_low) / 2.0, other.expires_at_ns + 1);
        assert_eq!(other.status, AutoSetupStatus::Expired);
    }

    #[test]
    fn missing_or_weak_candidates_are_not_invented() {
        assert!(generate_setup("BTCUSDT", &[], 0, &AutoThesisConfig::default()).is_none());
        let strict = AutoThesisConfig { min_score: 2.0, ..AutoThesisConfig::default() };
        assert!(generate_setup("BTCUSDT", &series(), 80 * 60_000_000_000, &strict).is_none());
    }
}
