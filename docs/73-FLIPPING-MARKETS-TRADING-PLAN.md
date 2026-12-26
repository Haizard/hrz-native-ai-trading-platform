# Flipping Markets Trading Plan 2.0

This concept family entry implements the supplied `ICT FULL.pdf`, whose title
page identifies it as *Flipping Markets Trading Plan 2.0*. It is the author's
specific supply/demand method, not a general or official ICT rulebook.

## Current implementation

- The chart panel exposes **Flipping Markets 2.0**. It draws detected supply
  and demand ranges by timeframe, labels the three-candle inefficiency (IFC),
  marks fresh versus mitigated ranges, and draws an entry, stop, and target
  when a completed-candle retest qualifies.
- The read-only `/flipping-markets/scan` endpoint scans H4, M15, M5, and M1.
  H4 is context; M15/M5/M1 offer progressively finer zone and retest context.
- `flipping_markets` is registered as a platform algo setup slave. It is
  enabled for context but cannot vote in fusion by default. A book setup does
  not bypass the platform's risk and execution gates.

## Rules and boundaries

The scan defines IFC as a three-candle gap. It associates the middle candle's
range with that gap and requires its close to clear the recent six-candle
extreme before accepting a zone. A later candle touching the zone marks its
first mitigation. A qualifying same-direction close after a touch produces a
setup; a 2R target is used when no opposing target is established. These are
explicit deterministic proxies for the book's discretionary “impulsive move,”
structure, control, and retest descriptions. Equal-high/low liquidity pools,
news scheduling, Budapest session filtering, zone-flip/CHoCH confirmation,
and the book's FX-specific pip stops are not currently implemented.

The current detector uses OHLC candles and does not observe resting liquidity.
It does not infer pip size for crypto or other non-FX symbols. It also does not
automatically move a position to break even ahead of news; those decisions
require broker-aware execution and economic-calendar safeguards. Use the
platform risk policy for account-level limits.

## Source references

Source: supplied *Flipping Markets Trading Plan 2.0* PDF (`docs/famouse
strategic/ICT FULL.pdf`): pp. 7–14 (IFC and zone validation), pp. 17–30
(control, flips, CHoCH and continuation), pp. 34–40 (H4/M15/M5/M1 workflow),
pp. 42–45 (equal highs/lows and liquidity grabs), and pp. 46–50 (risk and
checklist). The page references describe the book; unsupported discretionary
rules are not presented as implemented.
