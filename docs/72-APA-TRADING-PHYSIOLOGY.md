# APA Trading Physiology

Attach **APA Trading Physiology** from the Concept Family panel. The study
projects completed source candles onto the chart. The shared analyzer also
produces the bot's setup reports and the paper replay results.

## Study and drawings

- Types 1–3 use two-candle formations, including wick sweeps and closes beyond
  the prior candle. Type 4 requires a weekly or monthly wick overlap with a
  lower-timeframe formation.
- Zones show their direction, formation type and consumption. The midpoint
  marks 50% penetration. A close beyond the invalidation boundary retires a zone.
- Confirmed swing structure supplies validation and invalidation levels,
  pure or retracing phases, shifts, reclaim levels and sweep markers. Shift
  formations show their furthest deviation as a stop reference.
- Weekly and monthly cycles coordinate higher and lower resolutions. The
  nearest opposing higher-timeframe area is the first trouble area (FTA).
- Shift, flip type 1, flip type 2, liquidity engineering and FTA entry modules
  draw confirmed retests, entry, stop and target. Entry brackets are displayed
  on their source timeframe.

## Bot and replay

The slave ID is `apa_trading_physiology`. It reports context by default and
only supplies a fresh setup vote when a retest has closed. The master bot retains
control of execution and risk limits. To enable voting on a paper bot, call
`PUT /platform/algo/config` with
`{"bot_id":"<id>","apa_vote_enabled":true}`. Live bots cannot enable this
vote. Paper backtests can include the slave by ID.

The chart endpoint is `GET /apa/scan?symbol=BTCUSDT&timeframe=15m`.
Its response lists unavailable source timeframes. The gateway loads auxiliary
frames without changing the configured bot ladder. Monthly candles are
aggregated from complete daily calendars. Missing weekdays prevent an
aggregate, while weekends may be absent.

## Interpretation

The source is APA.pdf, particularly pages 8–38 for structure and liquidity,
39–59 for coordination and trouble areas, and 62–80 for entry modules. The
implementation translates the illustrated discretionary rules into testable
conditions. It uses two bars on each side to confirm swings, a sweep tolerance
of 5% of recent 14-bar average true range, and up to 24 bars for a retest.
Flip levels require at least three tests and H4 or higher. Stops include a
volatility buffer. Targets use 2R, capped at the first opposing area, and
setups with less than 1R to that area are rejected.

OHLC zones are estimates of possible liquidity, and cannot establish actual
resting orders or institutional intent. The fixed confidence score is a
heuristic. Validate results with venue costs and out-of-sample paper replay
before relying on the strategy.
