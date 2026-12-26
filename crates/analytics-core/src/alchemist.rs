//! Closed-candle Alchemist MSNR analysis. All timestamps are UTC nanoseconds.
//! The same point-in-time rules are used by the chart and the strategy slave.

use chrono::{Datelike, NaiveDate, TimeZone, Utc};
use serde::Serialize;

use crate::types::{Candle, Timeframe, NS_PER_SEC};

const HOUR: i64 = 3600 * NS_PER_SEC;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
/// Original polarity of a body level.
pub enum Side {
    /// V-shaped support.
    Support,
    /// A-shaped resistance.
    Resistance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
/// Lifecycle of a body level.
pub enum LevelState {
    /// No subsequent contact.
    Fresh,
    /// Contact without a closing break.
    Tested,
    /// A close crossed the level.
    Broken,
    /// A retest held on the opposite side.
    Flipped,
    /// The flipped level failed.
    Invalidated,
}

/// A state change at a candle close.
#[derive(Debug, Clone, Serialize)]
pub struct Transition {
    /// Timestamp of the observation.
    pub at_ns: i64,
    /// Current lifecycle state.
    pub state: LevelState,
}

/// A body-boundary level and its lifecycle.
#[derive(Debug, Clone, Serialize)]
pub struct Level {
    /// Source resolution.
    pub timeframe: Timeframe,
    /// Original polarity.
    pub side: Side,
    /// Lower price boundary.
    pub low: f64,
    /// Upper price boundary.
    pub high: f64,
    /// Opening time of the first formation candle.
    pub origin_ns: i64,
    /// Closing time of the formation.
    pub confirmed_ns: i64,
    /// Current lifecycle state.
    pub state: LevelState,
    /// Number of distinct contact episodes.
    pub touches: usize,
    /// Time-ordered state changes.
    pub history: Vec<Transition>,
}

impl Level {
    fn state_at(&self, at: i64) -> Option<LevelState> {
        if self.confirmed_ns > at {
            return None;
        }
        Some(
            self.history
                .iter()
                .rev()
                .find(|t| t.at_ns <= at)
                .map_or(LevelState::Fresh, |t| t.state),
        )
    }
}

/// A chart price and time coordinate.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Point {
    /// Timestamp of the observation.
    pub at_ns: i64,
    /// Price at the anchor.
    pub price: f64,
}

/// Measurements for one source resolution.
#[derive(Debug, Clone, Serialize)]
pub struct Frame {
    /// Source resolution.
    pub timeframe: Timeframe,
    /// Confirmed close-swing direction.
    pub bias: &'static str,
    /// Body levels and their lifecycle.
    pub levels: Vec<Level>,
    /// Latest same-side swing anchors.
    pub trend: Vec<Point>,
    /// Projected line endpoint at the break or latest candle.
    pub trend_end: Option<Point>,
    /// First confirmed close across the projected trendline.
    pub trend_break: Option<Point>,
    /// Latest qualifying Quasimodo path.
    pub qm: Vec<Point>,
    /// Fibonacci prices from the latest confirmed swing.
    pub fib: Vec<Point>,
}

/// Price range over a time interval.
#[derive(Debug, Clone, Serialize)]
pub struct SessionRange {
    /// Interval start.
    pub from_ns: i64,
    /// Interval end.
    pub to_ns: i64,
    /// Lower price boundary.
    pub low: f64,
    /// Upper price boundary.
    pub high: f64,
}

/// A completed entry sequence and proposed risk bracket.
#[derive(Debug, Clone, Serialize)]
pub struct Setup {
    /// Model variant.
    pub model: &'static str,
    /// Source resolution.
    pub timeframe: Timeframe,
    /// Expected direction.
    pub direction: &'static str,
    /// Whether the retest is current or historical.
    pub status: &'static str,
    /// Sweep or reference candle opening time.
    pub sweep_ns: i64,
    /// Price at the sweep extreme or reference edge.
    pub sweep_price: f64,
    /// Break candle opening time.
    pub break_ns: i64,
    /// Closing price of the break candle.
    pub break_price: f64,
    /// Opening time of the entry-zone source candle.
    pub zone_origin_ns: i64,
    /// Retest candle opening time.
    pub retest_ns: i64,
    /// Entry zone bottom.
    pub zone_low: f64,
    /// Entry zone top.
    pub zone_high: f64,
    /// Retest close.
    pub entry: f64,
    /// Proposed invalidation price.
    pub stop: f64,
    /// Proposed two-risk-unit target.
    pub target: f64,
    /// Parent level midpoint or reference edge.
    pub level: f64,
    /// Whether a known Fibonacci price overlaps the level.
    pub confluence: bool,
    /// Reference candle range when applicable.
    pub parent_range: Option<SessionRange>,
}

/// Chart and strategy analysis at a decision time.
#[derive(Debug, Default, Serialize)]
pub struct Analysis {
    /// Per-resolution measurements.
    pub frames: Vec<Frame>,
    /// Completed Asian ranges.
    pub sessions: Vec<SessionRange>,
    /// Completed entry sequences.
    pub setups: Vec<Setup>,
    /// Monthly structure from complete daily aggregates, when available.
    pub monthly_bias: Option<&'static str>,
}

fn valid(c: &Candle) -> bool {
    [c.open, c.high, c.low, c.close]
        .iter()
        .all(|v| v.is_finite() && *v > 0.0)
        && c.high >= c.open.max(c.close)
        && c.low <= c.open.min(c.close)
}

fn atr(cs: &[Candle], i: usize) -> f64 {
    let start = i.saturating_sub(13);
    let mut sum = 0.0;
    for j in start..=i {
        let c = &cs[j];
        let prev = if j == 0 { c.open } else { cs[j - 1].close };
        sum += (c.high - c.low)
            .max((c.high - prev).abs())
            .max((c.low - prev).abs());
    }
    (sum / (i - start + 1) as f64).max(cs[i].close * 1e-8)
}

fn levels(tf: Timeframe, cs: &[Candle]) -> Vec<Level> {
    let mut out: Vec<Level> = Vec::new();
    let mut in_touch: Vec<bool> = Vec::new();
    for i in 1..cs.len() {
        let c = &cs[i];
        let close_ns = c.open_time.saturating_add(tf.nanos());
        let tol = atr(cs, i.saturating_sub(1)) * 0.05;
        for (n, l) in out.iter_mut().enumerate() {
            if l.state == LevelState::Invalidated {
                continue;
            }
            let flipped = l.state == LevelState::Flipped;
            let resistance = (l.side == Side::Resistance) != flipped;
            let beyond = if resistance {
                c.close > l.high + tol
            } else {
                c.close < l.low - tol
            };
            let next = if l.state == LevelState::Broken {
                let original_resistance = l.side == Side::Resistance;
                let retest = c.low <= l.high + tol && c.high >= l.low - tol;
                let holds = if original_resistance {
                    c.close > l.high
                } else {
                    c.close < l.low
                };
                let fails = if original_resistance {
                    c.close < l.low - tol
                } else {
                    c.close > l.high + tol
                };
                if fails {
                    Some(LevelState::Invalidated)
                } else if retest && holds {
                    Some(LevelState::Flipped)
                } else {
                    None
                }
            } else if beyond {
                Some(if flipped {
                    LevelState::Invalidated
                } else {
                    LevelState::Broken
                })
            } else {
                let touched = c.low <= l.high + tol && c.high >= l.low - tol;
                if touched && !in_touch[n] {
                    l.touches += 1;
                }
                in_touch[n] = touched;
                if touched && l.state == LevelState::Fresh {
                    Some(LevelState::Tested)
                } else {
                    None
                }
            };
            if let Some(state) = next {
                if state != l.state {
                    l.state = state;
                    l.history.push(Transition {
                        at_ns: close_ns,
                        state,
                    });
                    in_touch[n] = false;
                }
            }
        }
        let p = &cs[i - 1];
        if p.open_time.saturating_add(tf.nanos()) != c.open_time {
            continue;
        }
        let side = if p.close > p.open && c.close < c.open {
            Some(Side::Resistance)
        } else if p.close < p.open && c.close > c.open {
            Some(Side::Support)
        } else {
            None
        };
        let Some(side) = side else {
            continue;
        };
        // A large opening gap is not a body boundary.
        if (p.close - c.open).abs() > tol * 4.0 {
            continue;
        }
        out.push(Level {
            timeframe: tf,
            side,
            low: p.close.min(c.open) - tol,
            high: p.close.max(c.open) + tol,
            origin_ns: p.open_time,
            confirmed_ns: close_ns,
            state: LevelState::Fresh,
            touches: 0,
            history: Vec::new(),
        });
        in_touch.push(false);
    }
    out
}

// Close-based pivots require two closed candles on each side.
fn pivots(cs: &[Candle]) -> Vec<(usize, bool, f64)> {
    pivots_with_step(cs, cs.first().map(|c| c.timeframe.nanos()))
}

fn pivots_with_step(cs: &[Candle], step: Option<i64>) -> Vec<(usize, bool, f64)> {
    let mut out: Vec<(usize, bool, f64)> = Vec::new();
    if cs.len() < 5 {
        return out;
    }
    for i in 2..cs.len() - 2 {
        if step.is_some_and(|step| {
            (i - 1..=i + 2).any(|j| cs[j].open_time != cs[j - 1].open_time + step)
        }) {
            continue;
        }
        let v = cs[i].close;
        let others = [
            cs[i - 2].close,
            cs[i - 1].close,
            cs[i + 1].close,
            cs[i + 2].close,
        ];
        let high = others.iter().all(|x| v > *x);
        let low = others.iter().all(|x| v < *x);
        if !high && !low {
            continue;
        }
        if let Some(last) = out.last_mut() {
            if last.1 == high {
                if (high && v > last.2) || (!high && v < last.2) {
                    *last = (i, high, v);
                }
                continue;
            }
        }
        out.push((i, high, v));
    }
    out
}

fn frame(tf: Timeframe, cs: &[Candle]) -> Frame {
    let ps = pivots(cs);
    let mut bias = "ranging";
    if ps.len() >= 4 {
        let a = &ps[ps.len() - 4..];
        if a[2].2 > a[0].2 && a[3].2 > a[1].2 {
            bias = "bullish";
        }
        if a[2].2 < a[0].2 && a[3].2 < a[1].2 {
            bias = "bearish";
        }
    }
    let point = |p: &(usize, bool, f64)| Point {
        at_ns: cs[p.0].open_time,
        price: p.2,
    };
    let high_side = bias == "bearish" || (bias == "ranging" && ps.last().is_some_and(|p| p.1));
    let anchors: Vec<_> = ps.iter().filter(|p| p.1 == high_side).collect();
    let mut trend = Vec::new();
    let mut trend_end = None;
    let mut trend_break = None;
    if anchors.len() >= 2 {
        let a = anchors[anchors.len() - 2];
        let b = anchors[anchors.len() - 1];
        if (high_side && b.2 < a.2) || (!high_side && b.2 > a.2) {
            trend = vec![point(a), point(b)];
            let slope = (b.2 - a.2) / (b.0 - a.0) as f64;
            for i in b.0 + 3..cs.len() {
                let projected = b.2 + slope * (i - b.0) as f64;
                let tolerance = atr(cs, i.saturating_sub(1)) * 0.05;
                let broken = if high_side {
                    cs[i].close > projected + tolerance
                } else {
                    cs[i].close < projected - tolerance
                };
                if broken {
                    trend_end = Some(Point {
                        at_ns: cs[i].open_time,
                        price: projected,
                    });
                    trend_break = Some(Point {
                        at_ns: cs[i].open_time,
                        price: cs[i].close,
                    });
                    break;
                }
            }
            if trend_end.is_none() && !cs.is_empty() {
                let i = cs.len() - 1;
                trend_end = Some(Point {
                    at_ns: cs[i].open_time,
                    price: b.2 + slope * (i - b.0) as f64,
                });
            }
        }
    }
    let mut fib = Vec::new();
    if ps.len() >= 2 {
        let a = ps[ps.len() - 2].2;
        let b = ps[ps.len() - 1].2;
        for ratio in [0.0, 0.236, 0.382, 0.5, 0.618, 0.786, 1.0, 1.272, 1.618] {
            fib.push(Point {
                at_ns: cs[ps[ps.len() - 1].0].open_time,
                price: b + (a - b) * ratio,
            });
        }
    }
    let mut qm = Vec::new();
    for w in ps.windows(4).rev() {
        let bearish = w[0].1 && !w[1].1 && w[2].1 && !w[3].1 && w[2].2 > w[0].2 && w[3].2 < w[1].2;
        let bullish = !w[0].1 && w[1].1 && !w[2].1 && w[3].1 && w[2].2 < w[0].2 && w[3].2 > w[1].2;
        if bearish || bullish {
            qm = w.iter().map(point).collect();
            break;
        }
    }
    Frame {
        timeframe: tf,
        bias,
        levels: levels(tf, cs),
        trend,
        trend_end,
        trend_break,
        qm,
        fib,
    }
}

fn date_at(ns: i64) -> Option<NaiveDate> {
    Utc.timestamp_opt(ns.div_euclid(NS_PER_SEC), 0)
        .single()
        .map(|d| d.date_naive())
}

fn sunday(year: i32, month: u32, ordinal: u32) -> Option<NaiveDate> {
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    let offset = (7 - first.weekday().num_days_from_sunday()) % 7;
    first.checked_add_days(chrono::Days::new((offset + 7 * (ordinal - 1)) as u64))
}

// UK changes at 01:00 UTC on the last Sunday in March and October.
fn london_offset(ns: i64) -> i64 {
    let Some(d) = date_at(ns) else {
        return 0;
    };
    let last_sunday = |m: u32| {
        let next = NaiveDate::from_ymd_opt(d.year(), m + 1, 1).unwrap();
        let last = next.pred_opt().unwrap();
        last - chrono::Duration::days(last.weekday().num_days_from_sunday() as i64)
    };
    let boundary =
        |day: NaiveDate| day.and_hms_opt(1, 0, 0).unwrap().and_utc().timestamp() * NS_PER_SEC;
    if ns >= boundary(last_sunday(3)) && ns < boundary(last_sunday(10)) {
        HOUR
    } else {
        0
    }
}

fn ny_offset(ns: i64) -> i64 {
    let Some(d) = date_at(ns) else {
        return -5 * HOUR;
    };
    let start = sunday(d.year(), 3, 2)
        .unwrap()
        .and_hms_opt(7, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp()
        * NS_PER_SEC;
    let end = sunday(d.year(), 11, 1)
        .unwrap()
        .and_hms_opt(6, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp()
        * NS_PER_SEC;
    if ns >= start && ns < end {
        -4 * HOUR
    } else {
        -5 * HOUR
    }
}

fn sessions(cs: &[Candle], tf: Timeframe) -> Vec<SessionRange> {
    if tf != Timeframe::M15 {
        return Vec::new();
    }
    let mut out: Vec<SessionRange> = Vec::new();
    for c in cs {
        let local = c.open_time + london_offset(c.open_time);
        let day = local - local.rem_euclid(24 * HOUR);
        let hour = (local - day) / HOUR;
        if hour >= 7 {
            continue;
        }
        let from = day - london_offset(c.open_time);
        if let Some(s) = out.last_mut().filter(|s| s.from_ns == from) {
            s.low = s.low.min(c.low);
            s.high = s.high.max(c.high);
            s.to_ns = c.open_time + tf.nanos();
        } else {
            out.push(SessionRange {
                from_ns: from,
                to_ns: c.open_time + tf.nanos(),
                low: c.low,
                high: c.high,
            });
        }
    }
    // Only complete ranges with all 28 quarter-hour bars are usable.
    out.into_iter()
        .filter(|s| {
            s.to_ns - s.from_ns == 7 * HOUR
                && cs
                    .iter()
                    .filter(|c| c.open_time >= s.from_ns && c.open_time < s.to_ns)
                    .count()
                    == 28
        })
        .collect()
}

fn model_setups(
    tf: Timeframe,
    cs: &[Candle],
    higher: &Frame,
    higher_bars: &[Candle],
    ranges: &[SessionRange],
) -> Vec<Setup> {
    let mut out = Vec::new();
    if cs.len() < 8 {
        return out;
    }
    for i in cs.len().saturating_sub(96).max(4)..cs.len() {
        let c = &cs[i];
        let now = c.open_time + tf.nanos();
        for l in higher.levels.iter().rev() {
            let Some(state) = l.state_at(now) else {
                continue;
            };
            if !matches!(
                state,
                LevelState::Fresh | LevelState::Tested | LevelState::Flipped
            ) {
                continue;
            }
            let support = (l.side == Side::Support) != (state == LevelState::Flipped);
            let sweep = if support {
                c.low < l.low && c.close > l.high
            } else {
                c.high > l.high && c.close < l.low
            };
            if !sweep {
                continue;
            }
            let parent_range = higher_bars
                .iter()
                .rev()
                .find(|h| h.open_time + higher.timeframe.nanos() <= c.open_time)
                .map(|h| SessionRange {
                    from_ns: h.open_time,
                    to_ns: h.open_time + higher.timeframe.nanos(),
                    low: h.low,
                    high: h.high,
                });
            if tf == Timeframe::M30
                && !parent_range.as_ref().is_some_and(|r| {
                    if support {
                        c.low < r.low && c.close > r.low
                    } else {
                        c.high > r.high && c.close < r.high
                    }
                })
            {
                continue;
            }
            let threshold = if support {
                cs[i - 3..i]
                    .iter()
                    .map(|x| x.high)
                    .fold(f64::NEG_INFINITY, f64::max)
            } else {
                cs[i - 3..i]
                    .iter()
                    .map(|x| x.low)
                    .fold(f64::INFINITY, f64::min)
            };
            let extreme = if support { c.low } else { c.high };
            let mut broken = None;
            for j in i + 1..(i + 7).min(cs.len()) {
                let x = &cs[j];
                if x.open_time != cs[j - 1].open_time + tf.nanos() {
                    break;
                }
                if (support && x.low < extreme) || (!support && x.high > extreme) {
                    break;
                }
                if (support && x.close > threshold) || (!support && x.close < threshold) {
                    broken = Some(j);
                    break;
                }
            }
            let Some(j) = broken else {
                continue;
            };
            let ob = (i..j).rev().find(|k| {
                if support {
                    cs[*k].close < cs[*k].open
                } else {
                    cs[*k].close > cs[*k].open
                }
            });
            let Some(k) = ob else {
                continue;
            };
            let lo = cs[k].open.min(cs[k].close);
            let hi = cs[k].open.max(cs[k].close);
            for r in j + 1..(j + 13).min(cs.len()) {
                let x = &cs[r];
                if x.open_time != cs[r - 1].open_time + tf.nanos() {
                    break;
                }
                if (support && x.low < extreme) || (!support && x.high > extreme) {
                    break;
                }
                let touch = x.low <= hi && x.high >= lo;
                let holds = if support { x.close > hi } else { x.close < lo };
                if !touch || !holds {
                    continue;
                }
                let london =
                    (x.open_time + london_offset(x.open_time)).rem_euclid(24 * HOUR) / HOUR;
                let asian_sweep = ranges
                    .iter()
                    .rev()
                    .find(|s| s.to_ns <= c.open_time && c.open_time - s.to_ns < 5 * HOUR)
                    .is_some_and(|s| {
                        if support {
                            c.low < s.low && c.close > s.low
                        } else {
                            c.high > s.high && c.close < s.high
                        }
                    });
                let sweep_london =
                    (c.open_time + london_offset(c.open_time)).rem_euclid(24 * HOUR) / HOUR;
                let model = if tf == Timeframe::M15
                    && london >= 8
                    && london < 10
                    && sweep_london >= 8
                    && sweep_london < 10
                    && asian_sweep
                {
                    "london_asian_sweep"
                } else if tf == Timeframe::M30 {
                    "h4_m30_crt"
                } else if higher.timeframe == Timeframe::H1 {
                    "h1_m15"
                } else {
                    "h4_m15"
                };
                let entry = x.close;
                let buffer = atr(cs, r) * 0.05;
                let stop = if support {
                    extreme - buffer
                } else {
                    extreme + buffer
                };
                let target = entry
                    + if support {
                        2.0 * (entry - stop)
                    } else {
                        -2.0 * (stop - entry)
                    };
                let level = (l.low + l.high) / 2.0;
                let known: Vec<_> = higher_bars
                    .iter()
                    .filter(|h| h.open_time + higher.timeframe.nanos() <= now)
                    .cloned()
                    .collect();
                let ps = pivots(&known);
                let confluence = if ps.len() >= 2 {
                    let a = ps[ps.len() - 2].2;
                    let b = ps[ps.len() - 1].2;
                    [0.236, 0.382, 0.5, 0.618, 0.786]
                        .iter()
                        .any(|r| ((b + (a - b) * r) - level).abs() <= (l.high - l.low))
                } else {
                    false
                };
                out.push(Setup {
                    model,
                    timeframe: tf,
                    direction: if support { "bullish" } else { "bearish" },
                    status: if r + 1 == cs.len() {
                        "confirmed"
                    } else {
                        "historical"
                    },
                    sweep_ns: c.open_time,
                    sweep_price: extreme,
                    break_ns: cs[j].open_time,
                    break_price: cs[j].close,
                    zone_origin_ns: cs[k].open_time,
                    retest_ns: x.open_time,
                    zone_low: lo,
                    zone_high: hi,
                    entry,
                    stop,
                    target,
                    level,
                    confluence,
                    parent_range,
                });
                break;
            }
            // One parent level per sweep is enough.
            break;
        }
    }
    out
}

// The reference is the 09:00 New York hour, followed by a 10:00 close
// outside its range. A return is eligible during the 11:00–13:00 window.
fn timed_setups(hours: &[Candle], bars: &[Candle]) -> Vec<Setup> {
    let mut out = Vec::new();
    for w in hours.windows(2) {
        let reference = &w[0];
        let confirm = &w[1];
        let local_hour =
            (reference.open_time + ny_offset(reference.open_time)).rem_euclid(24 * HOUR) / HOUR;
        if local_hour != 9 || confirm.open_time != reference.open_time + HOUR {
            continue;
        }
        let bullish = confirm.close > reference.high;
        let bearish = confirm.close < reference.low;
        if !bullish && !bearish {
            continue;
        }
        let start = confirm.open_time + HOUR;
        for (i, c) in bars
            .iter()
            .enumerate()
            .filter(|(_, c)| c.open_time >= start && c.open_time < start + 2 * HOUR)
        {
            let edge = if bullish {
                reference.high
            } else {
                reference.low
            };
            if (bullish && c.low < reference.low) || (bearish && c.high > reference.high) {
                break;
            }
            let touch = c.low <= edge && c.high >= edge;
            let holds = if bullish {
                c.close > edge
            } else {
                c.close < edge
            };
            if !touch || !holds {
                continue;
            }
            let buffer = atr(bars, i) * 0.05;
            let stop = if bullish {
                reference.low - buffer
            } else {
                reference.high + buffer
            };
            let risk = (c.close - stop).abs();
            out.push(Setup {
                model: "ny_h1_m15",
                timeframe: Timeframe::M15,
                direction: if bullish { "bullish" } else { "bearish" },
                status: if i + 1 == bars.len() {
                    "confirmed"
                } else {
                    "historical"
                },
                sweep_ns: reference.open_time,
                sweep_price: edge,
                break_ns: confirm.open_time,
                break_price: confirm.close,
                zone_origin_ns: reference.open_time,
                retest_ns: c.open_time,
                zone_low: reference.open.min(reference.close),
                zone_high: reference.open.max(reference.close),
                entry: c.close,
                stop,
                target: c.close + if bullish { 2.0 * risk } else { -2.0 * risk },
                level: edge,
                confluence: false,
                parent_range: Some(SessionRange {
                    from_ns: reference.open_time,
                    to_ns: reference.open_time + HOUR,
                    low: reference.low,
                    high: reference.high,
                }),
            });
            break;
        }
    }
    out
}

fn qm_setups(tf: Timeframe, cs: &[Candle]) -> Vec<Setup> {
    let ps = pivots(cs);
    let mut out = Vec::new();
    for w in ps.windows(4) {
        let bearish = w[0].1 && !w[1].1 && w[2].1 && !w[3].1 && w[2].2 > w[0].2 && w[3].2 < w[1].2;
        let bullish = !w[0].1 && w[1].1 && !w[2].1 && w[3].1 && w[2].2 < w[0].2 && w[3].2 > w[1].2;
        if !bearish && !bullish {
            continue;
        }
        let Some(break_i) = (w[2].0 + 1..=w[3].0).find(|&i| {
            if bullish {
                cs[i].close > w[1].2
            } else {
                cs[i].close < w[1].2
            }
        }) else {
            continue;
        };
        let shoulder = w[0].2;
        let tolerance = atr(cs, w[0].0) * 0.1;
        let head = if bullish {
            cs[w[2].0].low
        } else {
            cs[w[2].0].high
        };
        for r in w[3].0 + 3..(w[3].0 + 15).min(cs.len()) {
            let c = &cs[r];
            if cs[w[0].0 + 1..=r]
                .iter()
                .enumerate()
                .any(|(n, x)| x.open_time != cs[w[0].0 + n].open_time + tf.nanos())
            {
                break;
            }
            if (bullish && c.low < head) || (bearish && c.high > head) {
                break;
            }
            if c.low > shoulder + tolerance || c.high < shoulder - tolerance {
                continue;
            }
            if (bullish && c.close <= shoulder + tolerance)
                || (bearish && c.close >= shoulder - tolerance)
            {
                continue;
            }
            let buffer = atr(cs, r) * 0.05;
            let stop = if bullish {
                head - buffer
            } else {
                head + buffer
            };
            let risk = (c.close - stop).abs();
            out.push(Setup {
                model: "quasimodo",
                timeframe: tf,
                direction: if bullish { "bullish" } else { "bearish" },
                status: if r + 1 == cs.len() {
                    "confirmed"
                } else {
                    "historical"
                },
                sweep_ns: cs[w[2].0].open_time,
                sweep_price: w[2].2,
                break_ns: cs[break_i].open_time,
                break_price: cs[break_i].close,
                zone_origin_ns: cs[w[0].0].open_time,
                retest_ns: c.open_time,
                zone_low: shoulder - tolerance,
                zone_high: shoulder + tolerance,
                entry: c.close,
                stop,
                target: c.close + if bullish { 2.0 * risk } else { -2.0 * risk },
                level: shoulder,
                confluence: false,
                parent_range: None,
            });
            break;
        }
    }
    out
}

fn engulf_setups(h4: &[Candle], h2: &[Candle], parent: &Frame) -> Vec<Setup> {
    let mut out = Vec::new();
    for pair in h4.windows(2) {
        let p = &pair[0];
        let c = &pair[1];
        if c.open_time != p.open_time + Timeframe::H4.nanos() {
            continue;
        }
        let up = p.close < p.open && c.close > c.open && c.open <= p.close && c.close >= p.open;
        let down = p.close > p.open && c.close < c.open && c.open >= p.close && c.close <= p.open;
        if !up && !down {
            continue;
        }
        for l in parent.levels.iter().rev() {
            let Some(state) = l.state_at(c.open_time) else {
                continue;
            };
            if !matches!(
                state,
                LevelState::Fresh | LevelState::Tested | LevelState::Flipped
            ) {
                continue;
            }
            let resistance = (l.side == Side::Resistance) != (state == LevelState::Flipped);
            if (up && !resistance) || (down && resistance) {
                continue;
            }
            if (up && c.close <= l.high) || (down && c.close >= l.low) {
                continue;
            }
            let end = c.open_time + Timeframe::H4.nanos();
            // Refine the H4 decision zone with the last opposing H2 body
            // intersecting it during the engulfing formation.
            let base = h2
                .iter()
                .filter(|x| {
                    x.open_time >= p.open_time
                        && x.open_time + Timeframe::H2.nanos() <= end
                        && (if up {
                            x.close < x.open
                        } else {
                            x.close > x.open
                        })
                        && x.open.min(x.close) <= l.high
                        && x.open.max(x.close) >= l.low
                })
                .next_back();
            let (zone_low, zone_high, zone_origin) = base
                .map_or((l.low, l.high, l.origin_ns), |x| {
                    (x.open.min(x.close), x.open.max(x.close), x.open_time)
                });
            for (i, x) in h2
                .iter()
                .enumerate()
                .filter(|(_, x)| x.open_time >= end && x.open_time < end + 16 * HOUR)
            {
                if (up && x.close < zone_low) || (down && x.close > zone_high) {
                    break;
                }
                if x.low > zone_high || x.high < zone_low {
                    continue;
                }
                if (up && x.close <= zone_high) || (down && x.close >= zone_low) {
                    continue;
                }
                let buffer = atr(h2, i) * 0.05;
                let stop = if up {
                    zone_low - buffer
                } else {
                    zone_high + buffer
                };
                let risk = (x.close - stop).abs();
                out.push(Setup {
                    model: "h4_h2_engulfing",
                    timeframe: Timeframe::H2,
                    direction: if up { "bullish" } else { "bearish" },
                    status: if i + 1 == h2.len() {
                        "confirmed"
                    } else {
                        "historical"
                    },
                    sweep_ns: c.open_time,
                    sweep_price: (l.low + l.high) / 2.0,
                    break_ns: c.open_time,
                    break_price: c.close,
                    zone_origin_ns: zone_origin,
                    retest_ns: x.open_time,
                    zone_low,
                    zone_high,
                    entry: x.close,
                    stop,
                    target: x.close + if up { 2.0 * risk } else { -2.0 * risk },
                    level: (l.low + l.high) / 2.0,
                    confluence: false,
                    parent_range: None,
                });
                break;
            }
            break;
        }
    }
    out
}

/// Analyze only complete, valid candles at or before the supplied decision time.
#[must_use]
pub fn analyze(series: &[(Timeframe, Vec<Candle>)], as_of_ns: i64) -> Analysis {
    let clean: Vec<_> = series
        .iter()
        .map(|(tf, cs)| {
            let mut bars: Vec<_> = cs
                .iter()
                .filter(|c| {
                    c.timeframe == *tf
                        && valid(c)
                        && c.open_time.saturating_add(tf.nanos()) <= as_of_ns
                })
                .cloned()
                .collect();
            bars.sort_by_key(|c| c.open_time);
            bars.dedup_by_key(|c| c.open_time);
            if bars.len() > 500 {
                bars.drain(..bars.len() - 500);
            }
            (*tf, bars)
        })
        .collect();
    let frames: Vec<_> = clean
        .iter()
        .filter(|(_, cs)| !cs.is_empty())
        .map(|(tf, cs)| frame(*tf, cs))
        .collect();
    let ranges = clean
        .iter()
        .find(|(tf, _)| *tf == Timeframe::M15)
        .map_or_else(Vec::new, |(tf, cs)| sessions(cs, *tf));
    let mut setups = Vec::new();
    for (tf, cs) in &clean {
        if matches!(tf, Timeframe::M15 | Timeframe::M30 | Timeframe::H2) {
            setups.extend(qm_setups(*tf, cs));
        }
        let parent = match tf {
            Timeframe::M15 => Some(Timeframe::H4),
            Timeframe::M30 => Some(Timeframe::H4),
            _ => None,
        };
        if let Some(higher) = parent.and_then(|p| frames.iter().find(|f| f.timeframe == p)) {
            let higher_bars = &clean
                .iter()
                .find(|(p, _)| *p == higher.timeframe)
                .unwrap()
                .1;
            setups.extend(model_setups(*tf, cs, higher, higher_bars, &ranges));
        }
    }
    if let (Some((_, h4)), Some((_, h2)), Some(parent)) = (
        clean.iter().find(|(tf, _)| *tf == Timeframe::H4),
        clean.iter().find(|(tf, _)| *tf == Timeframe::H2),
        frames.iter().find(|f| f.timeframe == Timeframe::H4),
    ) {
        setups.extend(engulf_setups(h4, h2, parent));
    }
    if let (Some((_, hours)), Some((_, bars))) = (
        clean.iter().find(|(tf, _)| *tf == Timeframe::H1),
        clean.iter().find(|(tf, _)| *tf == Timeframe::M15),
    ) {
        setups.extend(timed_setups(hours, bars));
    }
    setups.sort_by_key(|s| s.retest_ns);
    let monthly_bias = clean
        .iter()
        .find(|(tf, _)| *tf == Timeframe::D1)
        .and_then(|(_, cs)| monthly_bias(cs, as_of_ns));
    Analysis {
        frames,
        sessions: ranges,
        setups,
        monthly_bias,
    }
}

// Aggregate only completed calendar months from contiguous daily candles.
fn monthly_bias(cs: &[Candle], now: i64) -> Option<&'static str> {
    let today = date_at(now)?;
    let mut months: Vec<Candle> = Vec::new();
    let mut month_key = None;
    let mut count = 0usize;
    let mut expected = 0usize;
    let mut contiguous = true;
    let mut previous = None;
    for c in cs {
        let d = date_at(c.open_time)?;
        let key = (d.year(), d.month());
        if key == (today.year(), today.month()) {
            break;
        }
        if month_key != Some(key) {
            if count != expected || !contiguous {
                months.pop();
            }
            let next = if d.month() == 12 {
                NaiveDate::from_ymd_opt(d.year() + 1, 1, 1)?
            } else {
                NaiveDate::from_ymd_opt(d.year(), d.month() + 1, 1)?
            };
            expected =
                (next - NaiveDate::from_ymd_opt(d.year(), d.month(), 1)?).num_days() as usize;
            months.push(c.clone());
            month_key = Some(key);
            count = 0;
            contiguous = true;
            previous = None;
        }
        if previous.is_some_and(|p| c.open_time != p + Timeframe::D1.nanos())
            || (count == 0 && d.day() != 1)
        {
            contiguous = false;
        }
        let m = months.last_mut()?;
        m.high = m.high.max(c.high);
        m.low = m.low.min(c.low);
        m.close = c.close;
        previous = Some(c.open_time);
        count += 1;
    }
    if count != expected || !contiguous {
        months.pop();
    }
    let ps = pivots_with_step(&months, None);
    if ps.len() < 4 {
        return None;
    }
    let p = &ps[ps.len() - 4..];
    Some(if p[2].2 > p[0].2 && p[3].2 > p[1].2 {
        "bullish"
    } else if p[2].2 < p[0].2 && p[3].2 < p[1].2 {
        "bearish"
    } else {
        "ranging"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(tf: Timeframe, t: i64, open: f64, high: f64, low: f64, close: f64) -> Candle {
        Candle {
            symbol: "TEST".into(),
            timeframe: tf,
            open_time: t,
            open,
            high,
            low,
            close,
            volume: 1.0,
            buy_volume: 0.0,
            sell_volume: 0.0,
        }
    }

    fn utc(y: i32, m: u32, d: u32, h: u32) -> i64 {
        NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(h, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp()
            * NS_PER_SEC
    }

    #[test]
    fn resistance_tracks_touch_break_retest_and_invalidation() {
        let tf = Timeframe::M15;
        let t = tf.nanos();
        let cs = vec![
            bar(tf, 0, 100., 111., 99., 110.),
            bar(tf, t, 110., 111., 104., 105.),
            bar(tf, 2 * t, 105., 110., 104., 108.),
            bar(tf, 3 * t, 108., 115., 107., 114.),
            bar(tf, 4 * t, 114., 115., 109., 113.),
            bar(tf, 5 * t, 113., 114., 103., 104.),
        ];
        let ls = levels(tf, &cs);
        let l = &ls[0];
        assert_eq!(l.side, Side::Resistance);
        assert_eq!(l.state_at(2 * t), Some(LevelState::Fresh));
        assert_eq!(
            l.history.iter().map(|x| x.state).collect::<Vec<_>>(),
            vec![
                LevelState::Tested,
                LevelState::Broken,
                LevelState::Flipped,
                LevelState::Invalidated
            ]
        );
        assert_eq!(l.touches, 1);
    }

    #[test]
    fn support_is_the_mirror_and_formation_is_not_a_touch() {
        let tf = Timeframe::M15;
        let t = tf.nanos();
        let cs = vec![
            bar(tf, 0, 110., 111., 99., 100.),
            bar(tf, t, 100., 106., 99., 105.),
            bar(tf, 2 * t, 105., 106., 90., 91.),
            bar(tf, 3 * t, 91., 101., 89., 95.),
        ];
        let ls = levels(tf, &cs);
        assert_eq!(ls[0].side, Side::Support);
        assert_eq!(ls[0].state, LevelState::Flipped);
        assert_eq!(ls[0].history[0].state, LevelState::Broken);
    }

    #[test]
    fn unfinished_and_future_candles_cannot_change_analysis() {
        let tf = Timeframe::M15;
        let t = tf.nanos();
        let cs = vec![
            bar(tf, 0, 100., 111., 99., 110.),
            bar(tf, t, 110., 111., 104., 105.),
            bar(tf, 2 * t, 105., 120., 100., 119.),
        ];
        let full = analyze(&[(tf, cs.clone())], 2 * t);
        let prefix = analyze(&[(tf, cs[..2].to_vec())], 2 * t);
        assert_eq!(
            serde_json::to_value(full).unwrap(),
            serde_json::to_value(prefix).unwrap()
        );
    }

    #[test]
    fn local_clocks_follow_dst_boundaries() {
        assert_eq!(london_offset(utc(2025, 3, 30, 0)), 0);
        assert_eq!(london_offset(utc(2025, 3, 30, 2)), HOUR);
        assert_eq!(london_offset(utc(2025, 10, 26, 2)), 0);
        assert_eq!(ny_offset(utc(2025, 3, 9, 6)), -5 * HOUR);
        assert_eq!(ny_offset(utc(2025, 3, 9, 8)), -4 * HOUR);
        assert_eq!(ny_offset(utc(2025, 11, 2, 7)), -5 * HOUR);
    }

    #[test]
    fn new_york_reference_requires_confirm_then_retest() {
        let t = utc(2025, 1, 15, 14);
        let hours = vec![
            bar(Timeframe::H1, t, 100., 105., 99., 103.),
            bar(Timeframe::H1, t + HOUR, 103., 109., 102., 108.),
        ];
        let bars = vec![bar(Timeframe::M15, t + 2 * HOUR, 108., 109., 104., 107.)];
        let setups = timed_setups(&hours, &bars);
        assert_eq!(setups.len(), 1);
        assert_eq!(setups[0].model, "ny_h1_m15");
        assert_eq!(setups[0].direction, "bullish");
        assert!(setups[0].stop < setups[0].entry && setups[0].target > setups[0].entry);
        assert!(timed_setups(&hours, &[bar(Timeframe::M15, t, 103., 106., 102., 105.)]).is_empty());
    }

    #[test]
    fn sweep_break_and_order_block_retest_form_a_setup() {
        let tf = Timeframe::M15;
        let step = tf.nanos();
        let start = Timeframe::H4.nanos();
        let mut bars: Vec<_> = (0..5)
            .map(|i| bar(tf, start + i * step, 102., 103., 101., 102.))
            .collect();
        bars.push(bar(tf, start + 5 * step, 102., 103., 98., 101.5));
        bars.push(bar(tf, start + 6 * step, 101.5, 106., 101., 105.));
        bars.push(bar(tf, start + 7 * step, 105., 105., 101.8, 104.));
        let mut parent = frame(Timeframe::H4, &[]);
        parent.levels.push(Level {
            timeframe: Timeframe::H4,
            side: Side::Support,
            low: 99.9,
            high: 100.1,
            origin_ns: 0,
            confirmed_ns: start,
            state: LevelState::Fresh,
            touches: 0,
            history: Vec::new(),
        });
        let result = model_setups(tf, &bars, &parent, &[], &[]);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].status, "confirmed");
        assert_eq!(result[0].direction, "bullish");
        assert!(result[0].stop < result[0].entry && result[0].target > result[0].entry);
        assert!(model_setups(tf, &bars[..7], &parent, &[], &[]).is_empty());
    }
}
