# Alchemist strategy review

Source is the locally supplied *Alchemist strategy simplified* by Bam FX. This
review uses PDF page numbers, counting the cover as page 1. The book's printed
numbers generally lag the PDF page numbers by one. The review covers the text
and the chart annotations. It is a design input for a future platform concept.

## Page and chart guide

| PDF pages | Lesson and chart interpretation |
| --- | --- |
| 1–3 | Cover, rights notice and introduction. The introduction emphasizes patience, adaptation and risk discipline. |
| 4–6 | Candles expose OHLC and rejection wicks. The line charts simplify the path to closing prices. The illustrations compare support/resistance reactions and the cleaner swing path used for levels and trendlines. |
| 7 | Trading discipline includes waiting for a setup, using higher-timeframe context and avoiding forced trades. The author discourages Mondays. Treat this as a hypothesis to test by market. |
| 8–9 | An A-shaped turn marks potential resistance near the bullish candle close and following bearish open. A V-shaped turn marks potential support near the bearish close and following bullish open. The diagrams emphasize body/open-close prices and ignore wicks when locating the initial level. |
| 10 | RBS is resistance broken upward and revisited as support. SBR is support broken downward and revisited as resistance. The text has a directional typo for SBR; the diagram shows the downward break. |
| 11 | Bearish and bullish Quasimodo examples show a swing extreme, a structure change and a return toward the earlier shoulder level. The entry labels mark the retest area. |
| 12 | Diagrams align horizontal body levels with sloping trendlines. The lower diagrams zoom into an HTF open/close decision area and a lower-timeframe hidden base. The word gap can mean an open/close area here. |
| 13–14 | The H4/2H example marks an H4 decision area at an HTF level, looks for a directional engulfing breakout, then refines the area on 2H for a possible RBS/SBR retest. |
| 15 | Illustrations distinguish single-touch rejection, regular levels, flipped levels and a head-and-shoulder style formation. Candle and line views describe the same reactions. |
| 16–17 | Storyline uses monthly/weekly/daily structure for bias. Daily can retrace against weekly direction, H4 identifies obstacles and H1 tests whether the direction holds. The diagrams show higher-timeframe zones and a lower-timeframe reaction. |
| 18–19 | Uptrend and downtrend examples combine a line-chart trendline, a body-level zone and a lower-timeframe break/retest. The marked entry and stop lines illustrate refinement rather than a universal distance. |
| 20–22 | MSNR distinguishes untouched and previously touched A/V or gap levels. Fibonacci retracements and extensions are overlaid on a swing; alignment with a fresh level is a possible confluence. Page 22 shows custom tool settings. |
| 23 | Buy and sell charts overlay Fibonacci bands on the relevant swing and mark a reaction in an MSNR area. The examples illustrate confluence and direction. |
| 24 | H4 establishes a key level and 15-minute candles refine the entry. The chart labels a sweep, a return to the key area and a line-chart break before entry. |
| 25–26 | London examples focus on EURUSD/GBPUSD, an Asian range, an H4 point of interest and a 15-minute sweep/reclaim during the stated London window. The buy and sell charts show opposite directions. The suggested 5–10 pip risk is contextual. |
| 27–29 | The 4H/30M MSNR + CRT examples mark an HTF range and key level. The bullish diagram sweeps below a level, shows a break and an OB retest; bearish diagrams mirror the idea. Lower-timeframe structure refines the entry. |
| 30 | A timed 1H/15M variant marks a reference candle, uses the following candle to establish direction and looks for a later return to the reference area. The XAUUSD example labels a lower-frame break and RBS retest. |
| 31–33 | XAUUSD and BTCUSD charts illustrate OB or SNR/OB entries; US30 charts show OB and SNR examples. One US30 example describes a delayed return around news. Page 33 closes the book. These are selected examples, without a reproducible performance dataset. |

## Concepts to represent

### Body levels and freshness

For an A level, the first candle closes bullish and the next opens near that
close and closes bearish. The anchor is the first close or the body boundary
between the two candles. A V level reverses the directions. The wick can extend
past the anchor. Mark the level only after the second candle closes.

The book describes freshness using subsequent wick contact. A proposed
implementation records the first later candle whose high-low interval touches
the zone, excluding formation candles. Define zone width and tolerance in ticks
or ATR. Track touch count and broken status separately. A level can be tested
and still hold. Continuous markets often have near-equal adjacent close/open
prices, so exact equality is unsuitable.

### Breaks, flips and Quasimodo

RBS requires a close above resistance and a later return from above. SBR requires
a close below support and a later return from below. A wick through the level
alone can be a sweep. A confirmed retest can be a separate state from the break.

For bearish QM, the chart suggests an established rise, a higher high, a break
below a prior swing low and a return toward the earlier shoulder. Bullish QM
mirrors the sequence. Specify swing confirmation and tolerance before coding.
Pivot events become available only after the required right-hand candles close.

### Storyline and trendlines

Classify each higher timeframe from confirmed swing structure as bullish,
bearish or ranging. Keep the individual classifications visible when they
disagree. Draw rising lines through confirmed lows and falling lines through
confirmed highs. The book favors a line view for refinement, which can be
implemented using closes. The chart also shows horizontal body levels near the
line. Define anchor selection, minimum separation, touch tolerance and a
close-based break rule.

### Fibonacci and confluence

Choose a confirmed swing leg and record both anchors and direction. Compute
retracements from the leg's end toward its start. The text lists 23.6, 38.2, 50,
61.8 and 78.6 percent, and extensions beyond the leg. The settings image shows
additional levels. Treat those as configurable. Confluence means a fresh MSNR
zone overlaps a selected retracement band within a stated tolerance. Preserve
both measurements in the output. A shared price level does not establish
independent predictive evidence.

### Sessions and range models

The London example combines a completed Asian range, H4 level and 15-minute
sweep/reclaim in a stated 08:00–10:00 London window. The diagrams call for a
line break before entry. Use timezone-aware session boundaries and specify the
Asian range window. The text calls London time GMT, which is ambiguous during
British summer time.

The 4H/30M CRT example shows a key level, a range boundary sweep, a reclaim or
structure break, and a possible lower-frame OB entry. The 1H/15M example uses
three successive time slots. The text mixes New York, London and Nigeria time.
One testable interpretation uses 09:00 New York as the reference, 10:00 for
direction and 11:00 for the retest window. Use the America/New_York timezone
and convert to UTC using the date. Define whether the confirming close must
cross the reference extreme or merely its close. The examples also show later
returns, so expiry needs an explicit rule.

## Platform mapping

| Existing area | Reuse and remaining work |
| --- | --- |
| `crates/market-data/src/concepts.rs` | Catalog includes order/rejection blocks, trendlines, Fibonacci, sessions and `candles.crt`. Catalog descriptions alone do not establish equivalence to the book. |
| `crates/analytics-core/src/events.rs` | Existing CRT, sweeps, engulfing and trendline events can supply evidence. Verify event definitions and timestamps against the proposed rules. |
| `crates/analytics-core/src/specialized_strategies.rs` | The existing MSNR profile detects a recent range breakout. Its CRT profile uses a recent range midpoint. Neither alone implements the book's body levels, freshness, retests or timed sequence. |
| `crates/analytics-core/src/sessions.rs` | Session windows and Asian ranges are useful building blocks. Defaults are fixed UTC windows, so local-time and daylight-saving handling needs attention. |
| `crates/platform-algo/src/adapters/concepts.rs` | Family slaves aggregate concept events. A multi-timeframe sequence needs a dedicated composer or strategy slave that tracks state across events. |
| `crates/analytics-core/src/concepts.rs` | User-authored candle patterns and bounded trendline concepts can express local pieces. Freshness, cross-timeframe sequencing and session state require additional logic. |

## Proposed indicator and slave design

Start with independently testable components and a composite named Alchemist
MSNR. Keep the chart overlay and the strategy decision separate.

1. Detect A/V body levels on completed candles. Store symbol, timeframe, anchor
   time, price bounds, direction, creation time, touch count and state.
2. Track fresh, touched, broken, flipped and invalidated states. Require
   subsequent closed candles for transitions. Make wick contact and close
   breakout tolerances configurable.
3. Build higher-timeframe bias from confirmed swings. Record conflicting
   frames and allow a neutral outcome.
4. Attach optional trendline, Fibonacci, session and CRT evidence. Track the
   swing anchors and levels that produced each result.
5. Recognize lower-timeframe sweep, reclaim, structure break and retest in
   chronological order. Expose pending, confirmed, expired and invalidated
   states. Preserve event times and reasons.
6. Emit a chart overlay and structured evidence. A paper strategy slave can
   consume confirmed evidence with an entry zone and an invalidation level.
   Keep voting off until the setup is validated.

The initial 4H/15M model can be tested independently of the 4H/2H and 4H/30M
variants. Add the timed 1H/15M model after resolving the clock and expiry rules.
The book does not specify one universal stop, target or sizing rule. Use the
platform's execution and risk controls, and record any proposed stop or target
assumptions explicitly.

## Validation plan

- Create synthetic fixtures for A/V, RBS/SBR, fresh and repeated touches,
  false breaks, QM, trendline breaks and expired setups.
- Check each event using only candles closed by its timestamp. Replay identical
  data incrementally and in batch and compare results.
- Test timezone changes, missing candles, gaps, spread and delayed retests.
- Compare the book's annotated examples against available matching historical
  data when exact symbols, timestamps and feeds are known. Charts alone do not
  establish fills or performance.
- Backtest variants by symbol and session with fees, spread and slippage.
  Evaluate out-of-sample and report trades, drawdown and sensitivity to
  thresholds. Keep session and weekday filters configurable.
