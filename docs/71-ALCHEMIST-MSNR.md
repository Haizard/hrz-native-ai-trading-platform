# Alchemist MSNR

The Concept Family panel contains **Alchemist MSNR** under its own group.
Attach it to a chart to display the study. It uses completed candles and
projects source-timeframe measurements onto the current chart.

## Chart

- A and V body-boundary zones, freshness, tested levels and RBS/SBR flips
- Confirmed close-swing trendlines and their closing breaks
- Quasimodo swing paths and shoulder levels
- Fibonacci retracements and extensions from the latest confirmed swing
- Weekly and daily structure, with monthly context when enough complete daily
  history is available
- Completed Asian ranges and reference ranges for timed and CRT setups
- Sweep, structure break, retest zone, entry, stop and 2R target annotations

The study uses close-based pivots with two candles on either side. Body zones
use a tolerance of 5% of the recent 14-bar average true range. The initial
level is confirmed at the second candle's close. A later close beyond the zone
breaks it, and a subsequent retest holding on the opposite side flips it.

## Setup models

The shared analyzer supports H4/M15, H4/M30 CRT, H4/H2 engulfing and
retest, and the timed H1/M15 sequence. The London variant requires an Asian
range sweep and retest during 08:00–10:00 London time. The Asian range is
00:00–07:00 London time and requires all 28 M15 candles. The timed variant
uses the 09:00 New York reference hour, the 10:00 confirming hour and an
11:00–13:00 return window. London and New York clocks account for current
daylight-saving rules.

Sweep setups require a subsequent close through the preceding three-candle
structure within six bars and an opposing candle body retest within twelve
bars. The H4/M30 variant also requires a sweep of the previous completed H4
range. Stops are placed beyond the sweep or reference with an ATR buffer.
Targets use a fixed 2R assumption. These are testable platform interpretations
of the book and require market-specific validation.

## Bot and replay

The platform slave ID is `alchemist_msnr`. It reports evidence on every
analysis and supplies a setup bracket only for a newly completed retest. It
does not place orders. Its vote is disabled by default. Enable it for a paper
bot with `PUT /platform/algo/config` using
`{"bot_id":"<id>","alchemist_vote_enabled":true}`. Set the flag to false to
disable voting. Live bots cannot enable this vote.

Paper backtests evaluate the slave with voting enabled. The gateway requests
H2, M30, daily and weekly auxiliary candles when H4 is in the configured
ladder. Auxiliary frames do not change the bot's configured observation
ladder or decision cadence. Missing venue data leaves the corresponding
models unavailable. The configured ladder must also contain H1 and M15 for
the timed model.

The chart endpoint is `GET /alchemist/scan?symbol=BTCUSDT&timeframe=15m`.
Its response includes `unavailable` source resolutions. The study is
deterministic and uses only candles closed by the decision timestamp. It has
not been validated for profitability or broker-specific execution costs.
