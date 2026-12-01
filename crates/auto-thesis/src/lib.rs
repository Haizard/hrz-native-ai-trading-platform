//! Deterministic thesis generation for watched symbols.
//!
//! No LLM is involved. The Core Analytics scanner proposes a setup from
//! completed candles, the thesis stays **pending** until price reaches the
//! entry, and a pure price check settles it as triggered, invalidated, hit or
//! expired. The gateway owns persistence and scheduling; this crate owns the
//! arithmetic and the lifecycle rules.

use analytics_core::events::{detect_events, EventConfig};
use analytics_core::multiscale::MultiTimeframeObservation;
use analytics_core::opportunity_scanner::{scan_instrument, InstrumentProfile};
use analytics_core::opportunity_scanner::InstrumentRegistry;
use analytics_core::specialized_strategies::{
    boom_crash, candle_range_theory, msnr, SpecializedStrategy,
};
use analytics_core::types::{Candle, Timeframe};
use market_data::concepts::concept_evidence_lines;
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

/// Concept Registry evidence for the same bars the scanner read.
///
/// Kept separate from setup selection so a detector can never quietly change
/// the geometry or turn a pending setup into an immediate entry. The lines are
/// the same `[concept v..] direction level -- status` strings the agent cites.
#[must_use]
fn concept_evidence(symbol: &str, series: &[(Timeframe, Vec<Candle>)]) -> Vec<String> {
    let mut evidence = Vec::new();
    for (timeframe, bars) in series {
        let events = detect_events(bars, symbol, &EventConfig::default());
        for line in concept_evidence_lines(events.iter(), 4) {
            evidence.push(format!("{timeframe}: {line}"));
        }
    }
    evidence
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
    let registry = InstrumentRegistry::new();
    let profile = registry
        .get(symbol)
        .map(|entry| entry.profile.clone())
        .unwrap_or_else(|| InstrumentProfile::new(symbol, ladder.clone()));
    let verdict = scan_instrument(
        &profile,
        &observation,
        "statistical",
    );
    if verdict.ranking_score < config.min_score {
        return None;
    }
    let setup = verdict.setup?;

    // Concept Registry detections ride the deterministic setup as evidence as
    // well. They are facts about the same bars, formatted by the same helper
    // the LLM theses cite, so an auto setup and an AI thesis never disagree
    // about what a BOS or an FVG was. They inform the reason list; they do not
    // override the scanner's geometry or turn a pending setup into an entry.
    let mut evidence = verdict.reasons;
    evidence.extend(concept_evidence(symbol, series));
    if let Some(finest) = series.last().map(|(_, candles)| candles.as_slice()) {
        let specialized = if symbol.to_ascii_uppercase().contains("BOOM")
            || symbol.to_ascii_uppercase().contains("CRASH")
        {
            boom_crash(finest, setup.timeframe)
                .map(|setup| (SpecializedStrategy::BoomCrash, setup.reasons))
        } else if symbol.to_ascii_uppercase().contains("VOLATILITY70")
            || symbol.to_ascii_uppercase().contains("VOLAT")
        {
            msnr(finest)
                .map(|setup| (SpecializedStrategy::Msnr, setup.reasons))
        } else if symbol.to_ascii_uppercase().contains("XAU")
            || symbol.to_ascii_uppercase().contains("GOLD")
        {
            candle_range_theory(finest)
                .map(|setup| (SpecializedStrategy::CandleRangeTheory, setup.reasons))
        } else {
            None
        };
        if let Some((strategy, reasons)) = specialized {
            evidence.push(format!("specialized strategy: {}", strategy.id()));
            evidence.extend(reasons);
        }
    }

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
        evidence,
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
    fn concept_detections_are_evidence_on_a_deterministic_setup() {
        // The auto engine has no LLM, so concept evidence has to be attached
        // here rather than prompted for. A bullish gap on the finest frame
        // must show up in the setup's reason list with the registry's id.
        let mut ladder = series();
        let (_, bars) = ladder.last_mut().expect("finest frame");
        let n = bars.len();
        let nanos = Timeframe::M5.nanos();
        bars[n - 3] = Candle {
            open_time: (n - 3) as i64 * nanos,
            open: 98.0,
            high: 100.0,
            low: 98.0,
            close: 99.0,
            ..bars[n - 3].clone()
        };
        bars[n - 2] = Candle {
            open_time: (n - 2) as i64 * nanos,
            open: 99.0,
            high: 110.0,
            low: 99.0,
            close: 105.0,
            ..bars[n - 2].clone()
        };
        bars[n - 1] = Candle {
            open_time: (n - 1) as i64 * nanos,
            open: 105.0,
            high: 109.0,
            low: 102.0,
            close: 106.0,
            ..bars[n - 1].clone()
        };
        let evidence = concept_evidence("BTCUSDT", &ladder);
        // The registry wraps this detector under its SMC concept; what must
        // survive is the citable level, not the internal event name.
        assert!(
            evidence
                .iter()
                .any(|line| line.contains("[smc.") && line.contains("zone 100..102")),
            "concept evidence missing from {evidence:?}"
        );
    }

    #[test]
    fn missing_or_weak_candidates_are_not_invented() {
        assert!(generate_setup("BTCUSDT", &[], 0, &AutoThesisConfig::default()).is_none());
        let strict = AutoThesisConfig { min_score: 2.0, ..AutoThesisConfig::default() };
        assert!(generate_setup("BTCUSDT", &series(), 80 * 60_000_000_000, &strict).is_none());
    }
}
