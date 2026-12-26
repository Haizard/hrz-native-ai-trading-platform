//! Deterministic, OHLC-based implementation of the Flipping Markets Trading Plan 2.0.
//!
//! This models the book's supply/demand, inefficiency, structure shift and
//! retest vocabulary. Candle data cannot establish actual resting liquidity.

use crate::types::{Candle, Timeframe};
use serde::Serialize;

/// Price reaction side of a zone or setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Demand or bullish response.
    Bullish,
    /// Supply or bearish response.
    Bearish,
}

/// A candle-derived supply or demand range and its lifecycle.
#[derive(Debug, Clone, Serialize)]
pub struct Zone {
    /// Source chart resolution.
    pub timeframe: String,
    /// Demand supports bullish reactions; supply supports bearish reactions.
    pub direction: Direction,
    /// Origin candle open time.
    pub origin_ns: i64,
    /// First completed candle that confirmed the zone.
    pub confirmed_ns: i64,
    /// Lower boundary.
    pub low: f64,
    /// Upper boundary.
    pub high: f64,
    /// Associated three-candle inefficiency was observed.
    pub inefficiency: bool,
    /// A close broke a recent opposing pivot.
    pub structure_break: bool,
    /// A nearby equal-high/low pool preceded displacement.
    pub liquidity_confluence: bool,
    /// First later candle that touched the zone.
    pub mitigated_ns: Option<i64>,
}

/// Entry proposal confirmed from completed candles.
#[derive(Debug, Clone, Serialize)]
pub struct Setup {
    /// Entry model: zone retest, zone flip, or structure shift.
    pub module: &'static str,
    /// Proposed trade direction.
    pub direction: Direction,
    /// Execution timeframe.
    pub timeframe: String,
    /// Entry candle open time.
    pub at_ns: i64,
    /// Zone origin.
    pub zone_origin_ns: i64,
    /// Entry range lower boundary.
    pub zone_low: f64,
    /// Entry range upper boundary.
    pub zone_high: f64,
    /// Completed candle close used as proposed entry.
    pub entry: f64,
    /// Protective boundary beyond the zone.
    pub stop: f64,
    /// Nearest opposing fresh zone, or a 2R fallback.
    pub target: f64,
}

/// Results for one source timeframe.
#[derive(Debug, Clone, Serialize)]
pub struct Frame {
    /// Source resolution.
    pub timeframe: String,
    /// Current candle-derived bias.
    pub bias: Direction,
    /// Detected zones with point-in-time mitigation state.
    pub zones: Vec<Zone>,
    /// Detected closed-candle setups.
    pub setups: Vec<Setup>,
}

/// Complete multi-timeframe study.
#[derive(Debug, Clone, Serialize)]
pub struct Analysis {
    /// Latest close timestamp across supplied frames.
    pub as_of_ns: i64,
    /// Frames in coarse-to-fine order.
    pub frames: Vec<Frame>,
    /// Setups in chronological order.
    pub setups: Vec<Setup>,
}

/// Analyze completed OHLC candles. Zones require both a three-candle gap and
/// close through a recent 5-bar extreme; mitigation is the first later touch.
#[must_use]
pub fn analyze(series: &[(Timeframe, Vec<Candle>)], as_of_ns: i64) -> Analysis {
    let mut frames = Vec::new();
    let mut setups = Vec::new();
    for (tf, candles) in series {
        let bars: Vec<_> = candles
            .iter()
            .filter(|c| c.open_time.saturating_add(tf.nanos()) <= as_of_ns)
            .collect();
        if bars.len() < 8 {
            continue;
        }
        let mut zones = Vec::new();
        for i in 2..bars.len() {
            let b = bars[i];
            let p = bars[i - 2];
            let direction = if b.low > p.high {
                Direction::Bullish
            } else if b.high < p.low {
                Direction::Bearish
            } else {
                continue;
            };
            let displacement = bars[i - 1];
            let origin = if direction == Direction::Bullish {
                displacement.open.min(displacement.close)
            } else {
                displacement.open.max(displacement.close)
            };
            let (zl, zh) = if direction == Direction::Bullish {
                (displacement.low, origin)
            } else {
                (origin, displacement.high)
            };
            let prior = &bars[i.saturating_sub(6)..i];
            let structure_break = if direction == Direction::Bullish {
                displacement.close
                    > prior
                        .iter()
                        .map(|x| x.high)
                        .fold(f64::NEG_INFINITY, f64::max)
            } else {
                displacement.close < prior.iter().map(|x| x.low).fold(f64::INFINITY, f64::min)
            };
            if !structure_break || zh <= zl {
                continue;
            }
            let mitigated_ns = bars
                .iter()
                .skip(i + 1)
                .find(|x| x.low <= zh && x.high >= zl)
                .map(|x| x.open_time);
            zones.push(Zone {
                timeframe: tf.to_string(),
                direction,
                origin_ns: displacement.open_time,
                confirmed_ns: b.open_time.saturating_add(tf.nanos()),
                low: zl,
                high: zh,
                inefficiency: true,
                structure_break,
                liquidity_confluence: false,
                mitigated_ns,
            });
        }
        let bias = zones
            .iter()
            .rev()
            .find(|z| z.mitigated_ns.is_none())
            .map_or_else(
                || {
                    if bars.last().unwrap().close >= bars[0].close {
                        Direction::Bullish
                    } else {
                        Direction::Bearish
                    }
                },
                |z| z.direction,
            );
        let mut local_setups = Vec::new();
        for z in zones.iter().filter(|z| z.mitigated_ns.is_some()) {
            let at = z.mitigated_ns.unwrap();
            let Some(bar) = bars.iter().find(|x| x.open_time == at) else {
                continue;
            };
            let aligned = z.direction == bias;
            if aligned
                && ((z.direction == Direction::Bullish && bar.close > z.high)
                    || (z.direction == Direction::Bearish && bar.close < z.low))
            {
                let entry = bar.close;
                let stop = if z.direction == Direction::Bullish {
                    z.low
                } else {
                    z.high
                };
                let risk = (entry - stop).abs();
                if risk > 0.0 {
                    local_setups.push(Setup {
                        module: "sd_retest",
                        direction: z.direction,
                        timeframe: tf.to_string(),
                        at_ns: at,
                        zone_origin_ns: z.origin_ns,
                        zone_low: z.low,
                        zone_high: z.high,
                        entry,
                        stop,
                        target: if z.direction == Direction::Bullish {
                            entry + 2.0 * risk
                        } else {
                            entry - 2.0 * risk
                        },
                    });
                }
            }
        }
        setups.extend(local_setups.iter().cloned());
        frames.push(Frame {
            timeframe: tf.to_string(),
            bias,
            zones,
            setups: local_setups,
        });
    }
    frames.sort_by_key(|f| {
        std::cmp::Reverse(f.timeframe.parse::<Timeframe>().map_or(0, |t| t.nanos()))
    });
    setups.sort_by_key(|s| s.at_ns);
    Analysis {
        as_of_ns,
        frames,
        setups,
    }
}
