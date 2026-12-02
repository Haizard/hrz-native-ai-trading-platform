# 64. Top-down Core Analytics (first implementation phase)

This document records the first implemented slice of the market reverse-engineering
research programme. It is deliberately narrower than the roadmap: the roadmap is a
multi-month research agenda, and nothing here claims an unvalidated predictive
edge.

## What is implemented

### Multiscale observation (`crates/analytics-core/src/multiscale.rs`)

`MultiTimeframeObservation` is the shared market representation for every
Core Analytics discipline:

- frames are ordered **coarsest to finest** (the top-down analytical direction);
- timeframes are data-driven — the caller supplies the ladder it actually has;
- completed candles are separated from the currently forming candle, so a
  discipline cannot read a close that was not known at the decision instant;
- a candle that *opens* after the decision is rejected as look-ahead;
- gaps, duplicates and out-of-order input are measured in `DataQuality`;
- `from_fine` reuses `resample_all`, so the buy/sell split and candle deltas are
  preserved by the existing bucket math rather than reimplemented.

### Hierarchical analysis (`crates/analytics-core/src/hierarchy.rs`)

`HierarchicalAnalyzer` runs a discipline's own per-frame function across the
observation and produces a standard `MultiscaleAnalysisResult`:

- one `TimeframeAnalysis` per usable frame;
- descriptive cross-timeframe relationships (alignment, conflict, state
  dependency, volatility transmission);
- `OpportunityCandidate`s on the finest frame, with supporting and conflicting
  evidence from higher frames;
- an `UncertaintyReport` listing limitations.

Two honesty rules are built into the types:

1. **Evidence strength is not a probability.** It lives in `f64 strength`
   fields. A `DirectionDistribution` can only be supplied by a caller with
   calibrated empirical frequencies, and the framework sets it to `None`.
2. **Relationships are descriptive.** `statistical_significance` is `None`
   until an out-of-sample research evaluation supplies it.

### Deterministic discipline adapters (`crates/analytics-core/src/disciplines.rs`)

Seven adapters reuse existing mathematics; none trains a model:

| Discipline | Existing function reused |
|---|---|
| `structure` | `detect_market_structure` |
| `hidden_state` | `hmm_regime` + `bayesian_drift` |
| `bayesian` | `bayesian_drift` |
| `volatility` | `garch` |
| `information` | `shannon_entropy` |
| `change_point` | `cusum_stat` |
| `statistical` | `zscore` |

`analyze_hierarchy(observation, discipline, model_version)` is the single entry
point used by callers.

### Agent tool (`crates/ai-agent/src/tools.rs`)

`analyze_multiscale(symbol, timeframes[], discipline, lookback?)` loads each
requested frame, builds the observation, calls `analytics_core::analyze_hierarchy`,
and returns the serialized result. The LLM still calculates nothing: the tool is
a thin data-loading wrapper. It is available to `market_analyst`, `whale_flow`,
`smc`, `risk`, and the orchestrator; its schema advertises exactly the discipline
names the core supports.

### Validation harness (`crates/analytics-core/src/validation.rs`)

`compare_hierarchies` evaluates single-frame, two-frame, three-frame, full and
ablation variants on an untouched chronological test segment:

- predictions use only candles that closed before each decision;
- labels are computed offline from future candles, after the decision;
- train and test are separated by an embargo of finest-frame bars so forward
  returns cannot overlap the boundary;
- reports include hit rate, false-signal rate and an **uncalibrated** strength
  error, plus explicit limitations;
- results are deterministic and a report with zero test samples is returned
  honestly rather than fabricated.

This satisfies the temporal-integrity requirements. It does **not** by itself
show that a hierarchy helps on real data: that requires running the harness on
multiple instruments and regimes and inspecting the ablations.

### Cross-scale dependence (`crates/analytics-core/src/cross_scale.rs`)

`reconstruct_multiscale` reconstructs each frame's bar-direction condition and
measures pairwise categorical mutual information between a higher frame's bar
state and a lower frame's bar state, aligning lower bars to higher buckets by
timestamp. Every estimate reports its sample count; significance is `None`
because it requires out-of-sample research. The research report additionally
aligns completed higher-frame log returns to lower-frame returns and measures
transfer entropy with a deterministic circular shift diagnostic. This
preserves repeated higher-frame values as blocks; its shift score is
exploratory, not proof of causal information or stable predictive value. Both
measures carry their own sample counts and are unavailable when there is not
enough overlap. This is an explicit cross-timeframe dependence layer — running
one model per frame is not hierarchical by itself.

### Market Reverse Engineering Lab (`crates/analytics-core/src/research_lab.rs`)

`run_lab` composes the six engines from the research programme:

1. **Structural discovery** — reuses `analyze_structure`.
2. **Participant behaviour** — reports the buy/sell aggressor split visible in
   candles. It explicitly does not claim to identify a participant class.
3. **Market state** — reuses the hidden-state/HMM adapter.
4. **Information discovery** — uses the strongest measured cross-scale
   categorical dependence, with sample count and no invented significance.
5. **Scenario simulation** — reuses the seeded stationary-bootstrap cone. It
   is reported as a scenario with zero evidence strength, never as evidence.
6. **Prediction validation** — reports that it requires historical outcomes and
   points to `validation::compare_hierarchies`; it never scores an unlabelled
   observation.

The lab is exposed as the agent tool `reverse_engineer_market(symbol,
timeframes[])`, which only loads market data and returns the core's report.
Its findings are hypotheses, not calibrated probabilities, and cannot bypass
strategy rules or the risk gate.

Each frame report also carries fixed-parameter, non-neural diagnostics:
multiresolution Haar energies, Hurst/multifractal summaries, a local-level
particle posterior with uncertainty bounds, BOCPD run length, a fixed-kernel
Hawkes-style event clustering diagnostic, an empirical Hill tail summary, and
a one-step split-conformal return interval from prior rolling one-step
forecast residuals. These are measurements/scenarios, not directional votes.
The Hawkes kernel is not fitted; the Hill estimate is finite-sample and
regime-sensitive; conformal nominal coverage can fail under time dependence
or drift. The interval is withheld when calibration history is too short.

The master tool additionally reports a fixed-kernel Hawkes-style diagnostic
from actual trade timestamps when trade history is available. It defines events
by an empirical trade-size threshold and keeps the decay/excitation parameters
fixed; this is still univariate descriptive event clustering, not a fitted or
causal point-process model.

The existing chronological validation harness compares timeframe hierarchy
ablations for one chosen discipline. It is not a competition across every
candidate engine, and drift reporting does not automatically suspend or
promote models. Those operations still require an explicit research run and
operator review.

`measure_dependency` skips lower bars whose higher bucket was not supplied, so
ladders with different coverage report only genuinely paired observations.
When no pair exists, the information engine reports zero strength with an
explicit explanation instead of omitting the engine.

### Opportunity scanner (`crates/analytics-core/src/opportunity_scanner.rs`)

`scan_instrument` implements the five-stage funnel: data quality → fast signal →
deep hierarchical analysis → independent confirmation → chart-ready setup. An
`InstrumentProfile` supplies the timeframes a symbol actually supports, so no
ladder is hardcoded. `SetupProposal` carries entry zone, stop, two reward
targets, an invalidation rule and the evidence that produced it. The ranking
score is explicitly not a probability, and a setup is still subject to strategy
rules and the existing risk gate.

### Continuous learning (`crates/analytics-core/src/continuous_learning.rs`)

`OutcomeLog` records predictions at decision time and settles them later with
labels computed from future candles; duplicate records and mismatched labels are
rejected. `detect_drift` compares the most recent settled outcomes against the
earlier baseline with a two-proportion z-statistic, and `evaluate_promotion`
requires both operator authorisation and actual improvement. It never promotes
a model on its own and never treats evidence strength as a probability.

### HTTP surface (`GET /scan/multiscale`)

`crates/api-gateway/src/multiscale_routes.rs` exposes the scanner as a public
read. Callers supply explicit `symbols` and a `timeframes` ladder; the route
loads completed candles through the same `WindowService` the charts and agent
read, builds one strict observation per symbol, and returns the scan verdict.
A proposed setup is converted into the chart engine's existing
`Overlay` shape (entry band, stop, targets), so no new scene field or drawing
type was needed. Three integration tests exercise the route through the real
router with candles seated in RAM.

The scan panel has a **Core scan** button. It calls the route for the named
symbol with a 4H/1H/15M/5M ladder and stores any proposed overlays, scoped to
that symbol, for injection into the next chart scene request. The shell never
calculates a price level: every overlay comes from the Rust scanner.

### Durable predictions (`0023_core_analytics_predictions.sql`)

The gateway persists decisions at `POST /analytics/predictions` and settles them
once from realized market data at `POST /analytics/predictions/settle`. Decision
fields are never rewritten: the same one-shot contract as `markov_evidence`
prevents hindsight from entering a reliability report. `GET /analytics/predictions`
lists a user's rows; `GET /analytics/drift` rebuilds the in-memory outcome ledger
from those rows and reports the core's drift and promotion decision. Promotion
requires explicit operator authorisation and remains a recommendation only.
Its empirical calibration is grouped by each prediction's original timeframe,
reported coarse-to-fine, and never pooled across resolutions. Each frame needs
20 valid settled samples before it gets a calibration report.

The agent's specialized-strategy and jump-process tools use the same validated,
coarse-to-fine `MultiTimeframeObservation` loader as the other multiscale reads.
Specialized candidates are reported per frame, with higher-frame conflicts
called out; jump statistics remain frame-local. Probability calibration likewise
requires each historical outcome to carry its prediction timeframe and reports
each frame independently. Its current market hierarchy is context only and does
not alter historical calibration samples.

`analyze_market_conclusion` computes the statistical, market-structure, and
seven-engine Markov hierarchies, an applicable specialized profile, jump
activity, the per-timeframe research lab, and optional historical calibration
and hierarchical-confirmation opportunity policy in one call. It returns all
detailed reports plus a deterministic
`ConsolidatedMarketConclusion`.
The statistical hierarchy supplies the primary directional context; Markov,
structure, indicator-family, scanner, specialized, pattern, liquidity, and
order-flow reports can align or conflict with it. An opposing Markov direction
makes the conclusion mixed, but Markov probabilities are not averaged with
statistical evidence. Research-lab findings and seeded scenarios remain
hypotheses, not directional votes. Jump activity remains non-directional;
calibration only qualifies historical reliability and never changes the
direction. The summary does not average these unlike measurements into a
probability. Calibration
observations are optional, must be real settled outcomes, and must match the
finest decision timeframe because the tool has one current evidence score to
calibrate; absent or insufficient samples are reported explicitly.

The research lab now returns separate structural, participant-heuristic,
hidden-state, and bootstrap-scenario findings for each requested timeframe.
Its legacy `findings` and consensus remain a compact finest-frame/cross-scale
summary for compatibility; the master thesis reads the per-frame reports and
does not treat that consensus as a trade signal. Kronos forecasts can be added
with `include_kronos_forecast=true`; pretrained inference runs independently
on each requested frame and remains a scenario rather than a directional vote.
The master does not fit the hierarchical HMM or train any model from market
history.

The master also returns the existing `MarketState` for each synchronized frame,
including CVD, VWAP, value-area profile, and structure with provenance. These
are diagnostics, not additional votes. If the trade-tick query is empty or
fails, the frame still reports candle-derived fields, but its rendered
absorption and imbalance lists are cleared and tick availability is explicit;
the separate top-down order-flow lane continues to use real trades only.

The same master call now evaluates the indicator heatmap on the validated
observation's completed candles. Its five chart concept families (trend,
momentum, volatility, volume, and statistical) retain their own per-frame
scores, indicator readings, metrics, and data caveats. Each directional family
anchors on its highest available directional timeframe and compares every
lower frame against that context; neutral or unavailable readings do not
silently become votes. Opposing family anchors or lower-frame conflicts make
the indicator-family result `mixed`. Volatility remains a risk regime and
never contributes a bullish or bearish direction. The six-value
`analyze_concepts_multiscale` helper remains a raw-series diagnostic: rising or
falling oscillator values are not interpreted as directional evidence.

The market conclusion compares the structural hierarchy and family result with
the statistical hierarchy and marks the overall status `mixed` when those
directional contexts oppose one another or when the families themselves conflict. Indicator
confluence is not treated as an independent probability and does not rewrite
scanner entry/stop/target geometry. Automatic thesis evidence uses the same
top-down family report. The AI thesis submission gate requires a successful
master result, including the family analysis; other tools alone cannot satisfy
that reconciliation step. The default thesis prelude does not fit the optional
hierarchical HMM on market data.

The master conclusion includes a separate fixed regime-conditioned weighting
diagnostic when at least 120 completed finest-frame candles are available. It
uses constant, documented source weights for trending, ranging, and volatile
regimes; it reports a signed score, not a probability, and cannot override the
statistical hierarchy or the final mixed-evidence status. The weights have not
been validated as a profitable ensemble.

The same master result now runs the candle-based pattern, zone, and liquidity
detectors across the synchronized completed-candle ladder. Pattern direction
anchors on the coarsest frame with a confirmed directional pattern; conflicting
patterns within a frame or lower-frame reversals remain explicit. Liquidity
direction is limited to the tool's deterministic swept-level reclaim checks;
unreclaimed pools are reported as levels, not directional signals. Supply,
demand, and support/resistance zones retain their own per-frame geometry rather
than being collapsed into directional votes. Lower-frame zones also report how
many bands overlap the coarsest available zone context; a lack of overlap is
reported as distinct geometry, not an opposing directional signal.

Order-flow is also reported per timeframe from real executed trade ticks:
signed aggressor volume, footprint imbalances, and absorption. The master
does not infer per-price flow from OHLCV candles. A missing or failed trade
query is represented as unavailable for that frame, while the candle-based
specialists remain usable. Pattern, liquidity, and order-flow lanes are compared
independently with the statistical hierarchy; a conflict makes the consolidated
status mixed. The thesis gate requires these specialist reports and their
alignment fields, but unavailable trade ticks are not silently treated as
neutral or as a bullish/bearish signal.

The automatic thesis engine uses the same conclusion builder. For calibration,
the gateway loads only settled `statistical` / model `1.0` predictions for the
same user and symbol, then calibrates the finest-frame hierarchy evidence only
against outcomes from that same timeframe. These samples add evidence to the
thesis but do not change scanner ranking or price geometry; conflicts between
the proposed setup and top-down context are stated in the conclusion.
When history is unavailable, the thesis labels calibration as unavailable.
It also includes Markov alignment and frame-local research findings in its
evidence, plus a separate hierarchical-confirmation opportunity-policy
decision. Auto-thesis is candle-only, so it explicitly labels tick-based
diagnostics unavailable; it does not run optional Kronos inference.

## What is explicitly not claimed

- no trained neural network, foundation model or learned weights;
- no information-transfer measurement across frames (only descriptive
  relationships);
- no universal or forward-looking calibrated probability of success; empirical
  calibration is historical, frame-specific and withheld below its sample minimum;
- no automatic trade generation — candidates still require the strategy rules,
  opportunity validation and the existing risk gate;
- no evidence that multiscale analysis outperforms a single-timeframe baseline
  on any instrument.

## Next phases from the roadmap

1. Run the validation harness across multiple instruments and regimes, inspect
   ablations, and keep only disciplines that show a reproducible benefit.
2. Opportunity validation, chart evidence display and scanner integration.
3. Only after validation: learned representations with an explicit training
   boundary outside the deterministic Rust runtime.

The real-data validation passes are recorded in `docs/65`. Aggregate results
fail the ablation test. A post-hoc regime split found a ranging-market benefit
for hidden-state analysis that survived an out-of-sample instrument holdout but
**did not replicate on an untouched older time window**, and every variant is
net-negative after a 10 bps round-trip cost. Nothing is promoted.

`neuro_market` provides the deterministic NEURO-MARKET primitives (masked-candle
reconstruction, packed signatures, similarity) without learned weights, exposed
as the `representation` discipline. A trained model remains a future decision.
