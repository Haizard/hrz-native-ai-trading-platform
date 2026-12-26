//! APA price-action study and point-in-time entry modules.
//! Liquidity areas are OHLC hypotheses and do not measure resting orders.

use chrono::{Datelike, NaiveDate, TimeZone, Utc};
use serde::Serialize;

use crate::types::{Candle, Timeframe, NS_PER_SEC};

const DAY: i64 = 86400 * NS_PER_SEC;

/// Source resolutions for the weekly and monthly APA cycles.
pub const SOURCE_TIMEFRAMES: &[Timeframe] = &[
    Timeframe::W1,
    Timeframe::D1,
    Timeframe::H4,
    Timeframe::H1,
    Timeframe::M30,
    Timeframe::M15,
    Timeframe::M5,
    Timeframe::M3,
    Timeframe::M1,
];

/// Direction of an APA area or setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Demand or a buy setup.
    Bullish,
    /// Supply or a sell setup.
    Bearish,
    /// No confirmed structure.
    Neutral,
}

/// A candle-derived area of liquidity.
#[derive(Debug, Clone, Serialize)]
pub struct Area {
    /// Source timeframe, including the aggregated calendar month.
    pub timeframe: String,
    /// Book classification, from 1 through 4.
    pub kind: u8,
    /// Expected reaction.
    pub direction: Direction,
    /// Formation opening time.
    pub origin_ns: i64,
    /// First time the complete formation was known.
    pub confirmed_ns: i64,
    /// Lower boundary.
    pub low: f64,
    /// Upper boundary.
    pub high: f64,
    /// Validation boundary.
    pub validation: f64,
    /// Invalidation boundary.
    pub invalidation: f64,
    /// Deepest observed penetration, in the range zero to one.
    pub consumption: f64,
    /// First close that consumed half the area.
    pub consumed_ns: Option<i64>,
    /// First close that invalidated the area.
    pub invalidated_ns: Option<i64>,
}

/// A close-based market shift and the formation it left.
#[derive(Debug, Clone, Serialize)]
pub struct Shift {
    /// Source timeframe.
    pub timeframe: String,
    /// Direction after the shift.
    pub direction: Direction,
    /// Close that crossed the protected swing.
    pub at_ns: i64,
    /// Protected swing price.
    pub shift_price: f64,
    /// Previous extreme that would reclaim the old direction.
    pub reclaim_price: f64,
    /// Furthest wick of the shift formation used for stop placement.
    pub fmd: f64,
    /// Formation origin.
    pub origin_ns: i64,
    /// Formation lower boundary.
    pub low: f64,
    /// Formation upper boundary.
    pub high: f64,
    /// Inside, outside, or combined formation.
    pub formation: &'static str,
    /// Transition, confirmed continuation, or reclaimed.
    pub state: &'static str,
    /// Time of the continuation close, when present.
    pub continuation_ns: Option<i64>,
    /// Close that reclaimed the previous trend, if any.
    pub reclaimed_ns: Option<i64>,
}

/// A sweep and close back across a prior confirmed swing.
#[derive(Debug, Clone, Serialize)]
pub struct Engineering {
    /// Source timeframe.
    pub timeframe: String,
    /// Expected reaction.
    pub direction: Direction,
    /// Sweep candle opening time.
    pub at_ns: i64,
    /// Swept swing price.
    pub level: f64,
    /// Furthest wick.
    pub extreme: f64,
}

/// A confirmed retest with a proposed execution bracket.
#[derive(Debug, Clone, Serialize)]
pub struct Setup {
    /// Entry module.
    pub module: &'static str,
    /// Retest timeframe.
    pub timeframe: String,
    /// Expected direction.
    pub direction: Direction,
    /// Constant timeframe area origin.
    pub parent_origin_ns: i64,
    /// Shift opening time.
    pub shift_ns: i64,
    /// Retest opening time.
    pub retest_ns: i64,
    /// Entry zone origin.
    pub zone_origin_ns: i64,
    /// Entry zone lower boundary.
    pub zone_low: f64,
    /// Entry zone upper boundary.
    pub zone_high: f64,
    /// Retest closing price.
    pub entry: f64,
    /// Proposed stop.
    pub stop: f64,
    /// Proposed target.
    pub target: f64,
    /// First opposing higher-timeframe trouble area, if present.
    pub fta: Option<Area>,
    /// Whether this retest is the latest completed candle.
    pub current: bool,
}

/// Latest close-confirmed continuation and its protected liquidity level.
#[derive(Debug, Clone, Serialize)]
pub struct TrendContext {
    /// Pure until price revisits the associated area.
    pub phase: &'static str,
    /// Direction of the continuation.
    pub direction: Direction,
    /// Swing broken by the continuation close.
    pub validation: f64,
    /// Protected opposite swing.
    pub invalidation: f64,
    /// Close time of the continuation.
    pub confirmed_ns: i64,
}

/// One source frame's detected structures.
#[derive(Debug, Clone, Serialize)]
pub struct Frame {
    /// Source timeframe.
    pub timeframe: String,
    /// Latest confirmed swing direction.
    pub bias: Direction,
    /// Latest continuation and retracement context.
    pub trend: Option<TrendContext>,
    /// Candle-derived liquidity areas.
    pub areas: Vec<Area>,
    /// Market shifts and reclaim states.
    pub shifts: Vec<Shift>,
    /// Liquidity sweeps.
    pub engineering: Vec<Engineering>,
}

/// Shared chart and bot result.
#[derive(Debug, Default, Serialize)]
pub struct Analysis {
    /// Per-timeframe measurements.
    pub frames: Vec<Frame>,
    /// Completed entry sequences.
    pub setups: Vec<Setup>,
}

#[derive(Clone)]
struct Bar {
    t: i64,
    end: i64,
    o: f64,
    h: f64,
    l: f64,
    c: f64,
}

fn valid(c: &Candle) -> bool {
    [c.open, c.high, c.low, c.close]
        .iter()
        .all(|v| v.is_finite() && *v > 0.0)
        && c.high >= c.open.max(c.close)
        && c.low <= c.open.min(c.close)
}

fn tolerance(b: &[Bar], i: usize) -> f64 {
    let start = i.saturating_sub(13);
    let sum: f64 = (start..=i)
        .map(|j| {
            let p = if j == 0 { b[j].o } else { b[j - 1].c };
            (b[j].h - b[j].l)
                .max((b[j].h - p).abs())
                .max((b[j].l - p).abs())
        })
        .sum();
    (sum / (i - start + 1) as f64 * 0.05).max(b[i].c * 1e-8)
}

fn area_state(a: &mut Area, b: &[Bar]) {
    let width = a.high - a.low;
    if width <= 0.0 {
        return;
    }
    for x in b.iter().filter(|x| x.t >= a.confirmed_ns) {
        let invalid = match a.direction {
            Direction::Bullish => x.c < a.invalidation,
            Direction::Bearish => x.c > a.invalidation,
            Direction::Neutral => false,
        };
        if invalid {
            a.invalidated_ns = Some(x.end);
            break;
        }
        let depth = match a.direction {
            Direction::Bullish => (a.high - x.l) / width,
            Direction::Bearish => (x.h - a.low) / width,
            Direction::Neutral => 0.0,
        }
        .clamp(0.0, 1.0);
        a.consumption = a.consumption.max(depth);
        if depth >= 0.5 && a.consumed_ns.is_none() {
            a.consumed_ns = Some(x.end);
        }
    }
}

fn candle_areas(name: &str, b: &[Bar]) -> Vec<Area> {
    let mut out = Vec::new();
    for i in 1..b.len() {
        let p = &b[i - 1];
        let c = &b[i];
        if p.end != c.t {
            continue;
        }
        let wick = c.h - c.l;
        if wick <= 0.0 {
            continue;
        }
        let up = c.c > c.o;
        let down = c.c < c.o;
        let bull_sweep = c.l < p.l && (c.o.min(c.c) - c.l) / wick >= 0.20;
        let bear_sweep = c.h > p.h && (c.h - c.o.max(c.c)) / wick >= 0.20;
        let found = if p.c > p.o && up && bull_sweep && c.c > p.c {
            Some((1, Direction::Bullish))
        } else if p.c < p.o && down && bear_sweep && c.c < p.c {
            Some((1, Direction::Bearish))
        } else if p.c < p.o && up && bull_sweep && c.c > p.h {
            Some((2, Direction::Bullish))
        } else if p.c > p.o && down && bear_sweep && c.c < p.l {
            Some((2, Direction::Bearish))
        } else if p.c < p.o && up && c.l >= p.l && c.c > p.h {
            Some((3, Direction::Bullish))
        } else if p.c > p.o && down && c.h <= p.h && c.c < p.l {
            Some((3, Direction::Bearish))
        } else {
            None
        };
        let Some((kind, direction)) = found else {
            continue;
        };
        let (low, high) = match (kind, direction) {
            (1 | 2, Direction::Bullish) => (c.l, p.l.min(p.o.min(p.c)).max(c.l)),
            (1 | 2, Direction::Bearish) => (p.h.max(p.o.max(p.c)).min(c.h), c.h),
            (_, _) => (p.o.min(p.c), p.o.max(p.c)),
        };
        if high <= low {
            continue;
        }
        let mut a = Area {
            timeframe: name.into(),
            kind,
            direction,
            origin_ns: p.t,
            confirmed_ns: c.end,
            low,
            high,
            validation: if direction == Direction::Bullish {
                p.h
            } else {
                p.l
            },
            invalidation: if direction == Direction::Bullish {
                low
            } else {
                high
            },
            consumption: 0.0,
            consumed_ns: None,
            invalidated_ns: None,
        };
        area_state(&mut a, &b[i + 1..]);
        out.push(a);
    }
    out
}

#[derive(Clone, Copy)]
struct Pivot {
    i: usize,
    high: bool,
    price: f64,
}

fn add_pivot(p: &mut Vec<Pivot>, b: &[Bar], i: usize) {
    let high = (i - 2..=i + 2).filter(|j| *j != i).all(|j| b[i].h > b[j].h);
    let low = (i - 2..=i + 2).filter(|j| *j != i).all(|j| b[i].l < b[j].l);
    if high == low {
        return;
    }
    let v = Pivot {
        i,
        high,
        price: if high { b[i].h } else { b[i].l },
    };
    if let Some(last) = p.last_mut() {
        if last.high == high {
            if (high && v.price > last.price) || (!high && v.price < last.price) {
                *last = v;
            }
            return;
        }
    }
    p.push(v);
}

fn bias(p: &[Pivot]) -> Direction {
    if p.len() < 4 {
        return Direction::Neutral;
    }
    let p = &p[p.len() - 4..];
    if p[2].price > p[0].price && p[3].price > p[1].price {
        Direction::Bullish
    } else if p[2].price < p[0].price && p[3].price < p[1].price {
        Direction::Bearish
    } else {
        Direction::Neutral
    }
}

fn structure(name: &str, b: &[Bar]) -> (Direction, Vec<Shift>, Vec<Engineering>) {
    let mut pivots: Vec<Pivot> = Vec::new();
    let mut shifts: Vec<Shift> = Vec::new();
    let mut engineering = Vec::new();
    for i in 5..b.len() {
        // The pivot is known before the current candle opens.
        add_pivot(&mut pivots, b, i - 3);
        if pivots.len() < 2 {
            continue;
        }
        let c = &b[i];
        let last = pivots[pivots.len() - 1];
        let dir = bias(&pivots);
        let tol = tolerance(b, i - 1);
        if last.high && c.h > last.price + tol && c.c < last.price {
            engineering.push(Engineering {
                timeframe: name.into(),
                direction: Direction::Bearish,
                at_ns: c.t,
                level: last.price,
                extreme: c.h,
            });
        } else if !last.high && c.l < last.price - tol && c.c > last.price {
            engineering.push(Engineering {
                timeframe: name.into(),
                direction: Direction::Bullish,
                at_ns: c.t,
                level: last.price,
                extreme: c.l,
            });
        }
        let protected = pivots.iter().rev().find(|p| {
            (dir == Direction::Bullish && !p.high) || (dir == Direction::Bearish && p.high)
        });
        let Some(protected) = protected else {
            continue;
        };
        let crossed = match dir {
            Direction::Bullish => b[i - 1].c >= protected.price && c.c < protected.price,
            Direction::Bearish => b[i - 1].c <= protected.price && c.c > protected.price,
            Direction::Neutral => false,
        };
        if !crossed {
            continue;
        }
        let next = if dir == Direction::Bullish {
            Direction::Bearish
        } else {
            Direction::Bullish
        };
        let extreme = pivots
            .iter()
            .rev()
            .find(|p| {
                (dir == Direction::Bullish && p.high) || (dir == Direction::Bearish && !p.high)
            })
            .map_or(last.price, |p| p.price);
        let candidates: Vec<_> = (i.saturating_sub(6)..i)
            .filter(|&j| {
                if next == Direction::Bullish {
                    b[j].c < b[j].o
                } else {
                    b[j].c > b[j].o
                }
            })
            .collect();
        let Some(&j) = candidates.last() else {
            continue;
        };
        let lo = b[j].l;
        let hi = b[j].h;
        let swing_lo = pivots
            .iter()
            .rev()
            .take(4)
            .map(|p| p.price)
            .fold(f64::INFINITY, f64::min);
        let swing_hi = pivots
            .iter()
            .rev()
            .take(4)
            .map(|p| p.price)
            .fold(f64::NEG_INFINITY, f64::max);
        let inside = candidates
            .iter()
            .any(|&k| b[k].l >= swing_lo && b[k].h <= swing_hi);
        let outside = candidates
            .iter()
            .any(|&k| b[k].l < swing_lo || b[k].h > swing_hi);
        let formation = match (inside, outside) {
            (true, true) => "inside_outside",
            (true, false) => "inside",
            _ => "outside",
        };
        let mut s = Shift {
            timeframe: name.into(),
            direction: next,
            at_ns: c.t,
            shift_price: protected.price,
            reclaim_price: extreme,
            fmd: if next == Direction::Bullish {
                b[j..=i].iter().map(|x| x.l).fold(f64::INFINITY, f64::min)
            } else {
                b[j..=i]
                    .iter()
                    .map(|x| x.h)
                    .fold(f64::NEG_INFINITY, f64::max)
            },
            origin_ns: b[j].t,
            low: lo,
            high: hi,
            formation,
            state: "transition",
            continuation_ns: None,
            reclaimed_ns: None,
        };
        for x in &b[i + 1..] {
            if (next == Direction::Bullish && x.c < extreme)
                || (next == Direction::Bearish && x.c > extreme)
            {
                s.state = "reclaimed";
                s.reclaimed_ns = Some(x.end);
                break;
            }
            if s.continuation_ns.is_none()
                && ((next == Direction::Bullish && x.c > c.h)
                    || (next == Direction::Bearish && x.c < c.l))
            {
                s.state = "confirmed";
                s.continuation_ns = Some(x.end);
            }
        }
        shifts.push(s);
    }
    (bias(&pivots), shifts, engineering)
}

fn trend_context(b: &[Bar], areas: &[Area]) -> Option<TrendContext> {
    let mut pivots = Vec::new();
    let mut trend: Option<TrendContext> = None;
    for i in 5..b.len() {
        add_pivot(&mut pivots, b, i - 3);
        let dir = bias(&pivots);
        let swing = pivots.iter().rev().find(|p| {
            (dir == Direction::Bullish && p.high) || (dir == Direction::Bearish && !p.high)
        });
        let protected = pivots.iter().rev().find(|p| {
            (dir == Direction::Bullish && !p.high) || (dir == Direction::Bearish && p.high)
        });
        if let (Some(s), Some(p)) = (swing, protected) {
            let crossed = if dir == Direction::Bullish {
                b[i - 1].c <= s.price && b[i].c > s.price
            } else {
                b[i - 1].c >= s.price && b[i].c < s.price
            };
            if crossed {
                trend = Some(TrendContext {
                    phase: "pure",
                    direction: dir,
                    validation: s.price,
                    invalidation: p.price,
                    confirmed_ns: b[i].end,
                });
            }
        }
        if let Some(t) = trend.as_mut() {
            if b[i].t < t.confirmed_ns || t.phase == "invalidated" {
                continue;
            }
            let invalid = if t.direction == Direction::Bullish {
                b[i].c < t.invalidation
            } else {
                b[i].c > t.invalidation
            };
            if invalid {
                t.phase = "invalidated";
                continue;
            }
            if areas.iter().any(|a| {
                a.direction == t.direction
                    && a.confirmed_ns <= b[i].t
                    && a.confirmed_ns >= t.confirmed_ns.saturating_sub(6 * (b[i].end - b[i].t))
                    && a.invalidated_ns.is_none_or(|n| n > b[i].t)
                    && touches(a, &b[i])
            }) {
                t.phase = "retracing";
            }
        }
    }
    trend
}

fn monthly(daily: &[Bar], now: i64) -> Vec<Bar> {
    let mut out = Vec::new();
    for b in daily {
        let Some(d) = Utc.timestamp_opt(b.t.div_euclid(NS_PER_SEC), 0).single() else {
            continue;
        };
        let Some(start) = NaiveDate::from_ymd_opt(d.year(), d.month(), 1) else {
            continue;
        };
        let (y, m) = if d.month() == 12 {
            (d.year() + 1, 1)
        } else {
            (d.year(), d.month() + 1)
        };
        let Some(end) = NaiveDate::from_ymd_opt(y, m, 1) else {
            continue;
        };
        let t = start.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp() * NS_PER_SEC;
        let end = end.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp() * NS_PER_SEC;
        if end > now {
            continue;
        }
        if let Some(last) = out.last_mut().filter(|x: &&mut Bar| x.t == t) {
            last.h = last.h.max(b.h);
            last.l = last.l.min(b.l);
            last.c = b.c;
        } else {
            out.push(Bar {
                t,
                end,
                o: b.o,
                h: b.h,
                l: b.l,
                c: b.c,
            });
        }
    }
    // Require a complete daily calendar for each monthly aggregate.
    out.retain(|m| {
        // Forex may omit weekends. Every weekday must be present.
        let mut t = m.t;
        while t < m.end {
            let weekday = Utc
                .timestamp_opt(t / NS_PER_SEC, 0)
                .single()
                .map(|d| d.weekday().num_days_from_monday());
            if weekday.is_some_and(|d| d < 5) && !daily.iter().any(|d| d.t == t) {
                return false;
            }
            t += DAY;
        }
        true
    });
    out
}

fn wick_overlap(name: &str, bars: &[Bar], lower: &[Frame]) -> Vec<Area> {
    let mut out = Vec::new();
    for w in bars.windows(2) {
        let (p, c) = (&w[0], &w[1]);
        let direction = if p.c > p.o && c.c > c.o {
            Direction::Bullish
        } else if p.c < p.o && c.c < c.o {
            Direction::Bearish
        } else {
            continue;
        };
        let (lo, hi) = if direction == Direction::Bullish {
            (p.l.max(c.l), p.o.min(p.c).min(c.o.min(c.c)))
        } else {
            (p.o.max(p.c).max(c.o.max(c.c)), p.h.min(c.h))
        };
        if hi <= lo {
            continue;
        }
        let confirmed = lower
            .iter()
            .flat_map(|f| &f.areas)
            .filter(|a| {
                a.direction == direction
                    && a.confirmed_ns >= c.t
                    && a.confirmed_ns <= c.end
                    && a.low <= hi
                    && a.high >= lo
            })
            .map(|a| a.confirmed_ns)
            .min();
        let Some(known) = confirmed else {
            continue;
        };
        out.push(Area {
            timeframe: name.into(),
            kind: 4,
            direction,
            origin_ns: p.t,
            confirmed_ns: c.end.max(known),
            low: lo,
            high: hi,
            validation: if direction == Direction::Bullish {
                hi
            } else {
                lo
            },
            invalidation: if direction == Direction::Bullish {
                lo
            } else {
                hi
            },
            consumption: 0.0,
            consumed_ns: None,
            invalidated_ns: None,
        });
    }
    out
}

fn touches(a: &Area, b: &Bar) -> bool {
    b.l <= a.high && b.h >= a.low
}

// Select the nearest opposing, still-valid higher-timeframe area at the entry close.
fn first_trouble(
    frames: &[Frame],
    raw: &[(String, Vec<Bar>)],
    tf: &str,
    direction: Direction,
    price: f64,
    at: i64,
) -> Option<Area> {
    let bull = direction == Direction::Bullish;
    frames
        .iter()
        .filter(|f| timeframe_rank(&f.timeframe) > timeframe_rank(tf))
        .flat_map(|f| &f.areas)
        .filter(|z| {
            z.confirmed_ns <= at
                && z.invalidated_ns.is_none_or(|t| t > at)
                && z.direction != direction
                && if bull { z.low > price } else { z.high < price }
        })
        .min_by(|a, b| {
            let da = if bull { a.low - price } else { price - a.high };
            let db = if bull { b.low - price } else { price - b.high };
            da.total_cmp(&db)
        })
        .cloned()
        .map(|mut z| {
            z.consumption = 0.0;
            z.consumed_ns = None;
            z.invalidated_ns = None;
            if let Some((_, bars)) = raw.iter().find(|(n, _)| n == &z.timeframe) {
                let known: Vec<_> = bars.iter().filter(|b| b.end <= at).cloned().collect();
                area_state(&mut z, &known);
            }
            z
        })
}

fn bracket_target(price: f64, stop: f64, direction: Direction, fta: Option<&Area>) -> Option<f64> {
    let risk = (price - stop).abs();
    if risk <= 0.0 || stop <= 0.0 {
        return None;
    }
    let bull = direction == Direction::Bullish;
    let mut target = if bull {
        price + 2.0 * risk
    } else {
        price - 2.0 * risk
    };
    if let Some(z) = fta {
        let edge = if bull { z.low } else { z.high };
        if (edge - price).abs() < risk {
            return None;
        }
        if bull {
            target = target.min(edge);
        } else {
            target = target.max(edge);
        }
    }
    (target > 0.0).then_some(target)
}

fn entries(frames: &[Frame], raw: &[(String, Vec<Bar>)]) -> Vec<Setup> {
    let mut out = Vec::new();
    // Constant and situational resolutions follow the book's weekly/monthly cycles.
    let pairs = [
        ("1mo", "1d"),
        ("1w", "4h"),
        ("1d", "4h"),
        ("1d", "1h"),
        ("4h", "1h"),
        ("1h", "15m"),
        ("30m", "5m"),
        ("15m", "3m"),
        ("5m", "1m"),
        ("3m", "1m"),
    ];
    for (parent_name, child_name) in pairs {
        let Some(parent) = frames.iter().find(|f| f.timeframe == parent_name) else {
            continue;
        };
        let Some(child) = frames.iter().find(|f| f.timeframe == child_name) else {
            continue;
        };
        let Some((_, bars)) = raw.iter().find(|(n, _)| n == child_name) else {
            continue;
        };
        for s in &child.shifts {
            let Some(si) = bars.iter().position(|b| b.t == s.at_ns) else {
                continue;
            };
            for a in parent.areas.iter().rev() {
                if a.direction != s.direction || a.confirmed_ns > s.at_ns {
                    continue;
                }
                let start = si.saturating_sub(24);
                let tap = (start..=si).find(|&i| {
                    bars[i].t >= a.confirmed_ns
                        && touches(a, &bars[i])
                        && a.consumed_ns.is_none_or(|t| t > bars[i].t)
                        && a.invalidated_ns.is_none_or(|t| t > bars[i].t)
                });
                let Some(tap) = tap else {
                    continue;
                };
                let mut module = "shift";
                let eng = child.engineering.iter().any(|e| {
                    e.direction == s.direction
                        && e.at_ns >= bars[tap].t
                        && e.at_ns <= s.at_ns
                        && ((e.level >= s.low && e.level <= s.high)
                            || (e.level >= a.low && e.level <= a.high))
                });
                let intermediate_eng = frames
                    .iter()
                    .filter(|f| {
                        timeframe_rank(&f.timeframe) > timeframe_rank(child_name)
                            && timeframe_rank(&f.timeframe) < timeframe_rank(parent_name)
                    })
                    .any(|f| {
                        f.engineering.iter().any(|e| {
                            e.direction == s.direction
                                && e.at_ns >= a.origin_ns
                                && e.at_ns <= s.at_ns
                                && e.level >= a.low
                                && e.level <= a.high
                        })
                    });
                if eng && intermediate_eng {
                    module = "liquidity_engineering";
                }
                if module == "shift"
                    && child_name == "1h"
                    && frames
                        .iter()
                        .find(|f| f.timeframe == "4h")
                        .is_some_and(|f| {
                            f.shifts.iter().any(|x| {
                                x.direction == s.direction
                                    && x.reclaimed_ns.is_none_or(|t| t > s.at_ns)
                                    && x.continuation_ns.is_some_and(|t| {
                                        t <= s.at_ns && s.at_ns - t < 24 * 3600 * NS_PER_SEC
                                    })
                            })
                        })
                {
                    module = "fta";
                }
                let setup_count = out.len();
                for r in si + 1..(si + 25).min(bars.len()) {
                    let x = &bars[r];
                    if (s.direction == Direction::Bullish && (x.c < s.low || x.c < s.reclaim_price))
                        || (s.direction == Direction::Bearish
                            && (x.c > s.high || x.c > s.reclaim_price))
                    {
                        break;
                    }
                    if a.invalidated_ns.is_some_and(|t| t <= x.end) {
                        break;
                    }
                    if x.l > s.high || x.h < s.low {
                        continue;
                    }
                    let holds = if s.direction == Direction::Bullish {
                        x.c > s.high
                    } else {
                        x.c < s.low
                    };
                    if !holds {
                        continue;
                    }
                    let pad = tolerance(bars, r);
                    let stop = if s.direction == Direction::Bullish {
                        s.fmd.min(s.low) - pad
                    } else {
                        s.fmd.max(s.high) + pad
                    };
                    let fta = first_trouble(frames, raw, child_name, s.direction, x.c, x.end);
                    let Some(target) = bracket_target(x.c, stop, s.direction, fta.as_ref()) else {
                        break;
                    };
                    out.push(Setup {
                        module,
                        timeframe: child_name.into(),
                        direction: s.direction,
                        parent_origin_ns: a.origin_ns,
                        shift_ns: s.at_ns,
                        retest_ns: x.t,
                        zone_origin_ns: s.origin_ns,
                        zone_low: s.low,
                        zone_high: s.high,
                        entry: x.c,
                        stop,
                        target,
                        fta,
                        current: r + 1 == bars.len(),
                    });
                    break;
                }
                if out.len() > setup_count {
                    break;
                }
            }
        }
    }
    out.extend(flip_entries(frames, raw));
    out.sort_by_key(|s| s.retest_ns);
    out
}

fn flip_entries(frames: &[Frame], raw: &[(String, Vec<Bar>)]) -> Vec<Setup> {
    let mut out = Vec::new();
    for parent in frames
        .iter()
        .filter(|f| timeframe_rank(&f.timeframe) >= 240)
    {
        let Some((_, pb)) = raw.iter().find(|(n, _)| n == &parent.timeframe) else {
            continue;
        };
        if pb.len() < 8 {
            continue;
        }
        for i in pb.len().saturating_sub(80).max(6)..pb.len() {
            let tol = tolerance(pb, i - 1) * 2.0;
            for bullish in [true, false] {
                let level = if bullish { pb[i - 1].h } else { pb[i - 1].l };
                let crossed = if bullish {
                    pb[i - 1].c <= level && pb[i].c > level + tol
                } else {
                    pb[i - 1].c >= level && pb[i].c < level - tol
                };
                if !crossed {
                    continue;
                }
                let touches = (i.saturating_sub(80)..i.saturating_sub(1))
                    .filter(|&j| {
                        let extreme = if bullish { pb[j].h } else { pb[j].l };
                        (extreme - level).abs() <= tol
                            && (j == 0
                                || ((if bullish { pb[j - 1].h } else { pb[j - 1].l }) - level)
                                    .abs()
                                    > tol)
                    })
                    .count();
                if touches < 2 {
                    continue;
                } // plus the break candle's preceding test
                let direction = if bullish {
                    Direction::Bullish
                } else {
                    Direction::Bearish
                };
                let single = parent.areas.iter().rev().find(|a| {
                    a.confirmed_ns <= pb[i].t
                        && a.invalidated_ns.is_none_or(|t| t > pb[i].t)
                        && (a.low - level).abs().min((a.high - level).abs()) <= tol * 3.0
                });
                let Some(single) = single else {
                    continue;
                };
                let lo = pb[i - 1].l.min(pb[i - 2].l);
                let hi = pb[i - 1].h.max(pb[i - 2].h);
                let higher_wick = frames
                    .iter()
                    .filter(|f| timeframe_rank(&f.timeframe) > timeframe_rank(&parent.timeframe))
                    .filter_map(|f| raw.iter().find(|(n, _)| n == &f.timeframe))
                    .any(|(_, bs)| {
                        bs.iter()
                            .filter(|b| b.end <= pb[i].end)
                            .rev()
                            .take(4)
                            .any(|b| {
                                (b.l <= hi && b.o.min(b.c) >= lo && b.l < b.o.min(b.c))
                                    || (b.h >= lo && b.o.max(b.c) <= hi && b.h > b.o.max(b.c))
                            })
                    });
                for child in frames
                    .iter()
                    .filter(|f| timeframe_rank(&f.timeframe) < timeframe_rank(&parent.timeframe))
                {
                    let Some((_, cb)) = raw.iter().find(|(n, _)| n == &child.timeframe) else {
                        continue;
                    };
                    for e in child.engineering.iter().filter(|e| {
                        e.direction == direction
                            && e.at_ns >= pb[i].end
                            && (e.level - level).abs() <= tol * 4.0
                    }) {
                        let Some(k) = cb.iter().position(|b| b.t == e.at_ns) else {
                            continue;
                        };
                        let (zlo, zhi, origin) = if higher_wick {
                            (lo, hi, pb[i - 2].t)
                        } else {
                            (single.low, single.high, single.origin_ns)
                        };
                        let mut r = k + 1;
                        while r < cb.len() && r < k + 25 {
                            let b = &cb[r];
                            if (bullish && b.c < zlo) || (!bullish && b.c > zhi) {
                                break;
                            }
                            if b.l <= zhi
                                && b.h >= zlo
                                && ((bullish && b.c > zhi) || (!bullish && b.c < zlo))
                            {
                                let pad = tolerance(cb, r);
                                let stop = if bullish { zlo - pad } else { zhi + pad };
                                let fta = first_trouble(
                                    frames,
                                    raw,
                                    &child.timeframe,
                                    direction,
                                    b.c,
                                    b.end,
                                );
                                if let Some(target) =
                                    bracket_target(b.c, stop, direction, fta.as_ref())
                                {
                                    out.push(Setup {
                                        module: if higher_wick { "flip_2" } else { "flip_1" },
                                        timeframe: child.timeframe.clone(),
                                        direction,
                                        parent_origin_ns: single.origin_ns,
                                        shift_ns: pb[i].t,
                                        retest_ns: b.t,
                                        zone_origin_ns: origin,
                                        zone_low: zlo,
                                        zone_high: zhi,
                                        entry: b.c,
                                        stop,
                                        target,
                                        fta,
                                        current: r + 1 == cb.len(),
                                    });
                                }
                                break;
                            }
                            r += 1;
                        }
                    }
                }
            }
        }
    }
    out
}

fn timeframe_rank(s: &str) -> i64 {
    match s {
        "1mo" => 43200,
        "1w" => 10080,
        "1d" => 1440,
        "4h" => 240,
        "3d" => 4320,
        "12h" => 720,
        "8h" => 480,
        "6h" => 360,
        "2h" => 120,
        "1h" => 60,
        "30m" => 30,
        "15m" => 15,
        "5m" => 5,
        "3m" => 3,
        "1m" => 1,
        _ => 0,
    }
}

/// Analyze completed candles only, using calendar months derived from complete days.
#[must_use]
pub fn analyze(series: &[(Timeframe, Vec<Candle>)], now: i64) -> Analysis {
    let mut raw: Vec<(String, Vec<Bar>)> = Vec::new();
    for (tf, cs) in series {
        let mut b: Vec<_> = cs
            .iter()
            .filter(|c| {
                c.timeframe == *tf && valid(c) && c.open_time.saturating_add(tf.nanos()) <= now
            })
            .map(|c| Bar {
                t: c.open_time,
                end: c.open_time + tf.nanos(),
                o: c.open,
                h: c.high,
                l: c.low,
                c: c.close,
            })
            .collect();
        b.sort_by_key(|x| x.t);
        b.dedup_by_key(|x| x.t);
        if b.len() > 500 {
            b.drain(..b.len() - 500);
        }
        if !b.is_empty() {
            raw.push((tf.to_string(), b));
        }
    }
    if let Some((_, daily)) = raw.iter().find(|(n, _)| n == "1d") {
        let months = monthly(daily, now);
        if !months.is_empty() {
            raw.push(("1mo".into(), months));
        }
    }
    raw.sort_by_key(|(n, _)| std::cmp::Reverse(timeframe_rank(n)));
    let mut frames: Vec<Frame> = Vec::new();
    for (name, b) in raw.iter().rev() {
        let (bias, shifts, engineering) = structure(name, b);
        let mut areas = candle_areas(name, b);
        if timeframe_rank(name) >= timeframe_rank("1w") {
            let lower: Vec<_> = frames
                .iter()
                .filter(|f| timeframe_rank(&f.timeframe) < timeframe_rank(name))
                .map(|f| Frame {
                    timeframe: f.timeframe.clone(),
                    bias: f.bias,
                    areas: f.areas.clone(),
                    trend: None,
                    shifts: Vec::new(),
                    engineering: Vec::new(),
                })
                .collect();
            let mut overlap = wick_overlap(name, b, &lower);
            for a in &mut overlap {
                area_state(a, b);
            }
            areas.extend(overlap);
        }
        let trend = trend_context(b, &areas);
        frames.push(Frame {
            timeframe: name.clone(),
            bias,
            trend,
            areas,
            shifts,
            engineering,
        });
    }
    frames.sort_by_key(|f| std::cmp::Reverse(timeframe_rank(&f.timeframe)));
    let setups = entries(&frames, &raw);
    Analysis { frames, setups }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(tf: Timeframe, t: i64, o: f64, h: f64, l: f64, c: f64) -> Candle {
        Candle {
            symbol: "TEST".into(),
            timeframe: tf,
            open_time: t,
            open: o,
            high: h,
            low: l,
            close: c,
            volume: 1.0,
            buy_volume: 0.0,
            sell_volume: 0.0,
        }
    }
    fn b(t: i64, o: f64, h: f64, l: f64, c: f64) -> Bar {
        Bar {
            t,
            end: t + 1,
            o,
            h,
            l,
            c,
        }
    }
    #[test]
    fn classifies_sweep_and_opposing_candle_formations() {
        let cases = [
            (1, b(0, 100., 106., 99., 105.), b(1, 105., 108., 97., 107.)),
            (2, b(0, 105., 106., 99., 100.), b(1, 100., 108., 97., 107.)),
            (3, b(0, 105., 106., 99., 100.), b(1, 100., 108., 99., 107.)),
        ];
        for (kind, p, c) in cases {
            let a = candle_areas("1h", &[p, c]);
            assert_eq!(a.len(), 1);
            assert_eq!(a[0].kind, kind);
            assert_eq!(a[0].direction, Direction::Bullish);
        }
    }
    #[test]
    fn consumption_and_invalidation_are_separate_close_events() {
        let mut a = Area {
            timeframe: "1h".into(),
            kind: 1,
            direction: Direction::Bullish,
            origin_ns: 0,
            confirmed_ns: 1,
            low: 90.,
            high: 100.,
            validation: 105.,
            invalidation: 90.,
            consumption: 0.,
            consumed_ns: None,
            invalidated_ns: None,
        };
        area_state(
            &mut a,
            &[
                b(1, 102., 104., 96., 103.),
                b(2, 103., 104., 94., 101.),
                b(3, 101., 102., 88., 89.),
            ],
        );
        assert_eq!(a.consumed_ns, Some(3));
        assert_eq!(a.invalidated_ns, Some(4));
    }
    #[test]
    fn unfinished_and_future_candles_do_not_change_analysis() {
        let tf = Timeframe::H1;
        let t = tf.nanos();
        let cs = vec![
            bar(tf, 0, 100., 106., 99., 105.),
            bar(tf, t, 105., 108., 97., 107.),
            bar(tf, 2 * t, 107., 109., 90., 91.),
        ];
        let full = analyze(&[(tf, cs.clone())], 2 * t);
        let prefix = analyze(&[(tf, cs[..2].to_vec())], 2 * t);
        assert_eq!(
            serde_json::to_value(full).unwrap(),
            serde_json::to_value(prefix).unwrap()
        );
    }
    #[test]
    fn monthly_requires_a_complete_calendar() {
        let start = Utc
            .with_ymd_and_hms(2025, 1, 1, 0, 0, 0)
            .unwrap()
            .timestamp()
            * NS_PER_SEC;
        let days: Vec<_> = (0..31)
            .map(|i| Bar {
                t: start + i * DAY,
                end: start + (i + 1) * DAY,
                o: 100.,
                h: 110.,
                l: 90.,
                c: 105.,
            })
            .collect();
        assert_eq!(monthly(&days, start + 31 * DAY).len(), 1);
        assert!(monthly(&days, start + 30 * DAY).is_empty());
        assert!(monthly(&days[1..], start + 31 * DAY).is_empty());
    }
    #[test]
    fn wick_overlap_requires_lower_timeframe_confirmation() {
        let bars = [b(0, 100., 105., 95., 104.), b(1, 101., 106., 96., 105.)];
        assert!(wick_overlap("1w", &bars, &[]).is_empty());
        let lower = Frame {
            timeframe: "1h".into(),
            bias: Direction::Bullish,
            trend: None,
            shifts: vec![],
            engineering: vec![],
            areas: vec![Area {
                timeframe: "1h".into(),
                kind: 1,
                direction: Direction::Bullish,
                origin_ns: 0,
                confirmed_ns: 2,
                low: 96.,
                high: 99.,
                validation: 105.,
                invalidation: 96.,
                consumption: 0.,
                consumed_ns: None,
                invalidated_ns: None,
            }],
        };
        assert_eq!(wick_overlap("1w", &bars, &[lower]).len(), 1);
    }
}
