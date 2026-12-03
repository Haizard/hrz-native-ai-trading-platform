# 66. Implementation status of the market reverse-engineering discussion

This records what from `reverse engeneering.md` is actually implemented, what
is deliberately not, and how to reach each capability. It is written so a
reader can distinguish working code from research intent.

## Implemented

| Discussion item | Where | Exposed as |
|---|---|---|
| Synchronized multiscale observations, no look-ahead, data quality | `analytics-core/src/multiscale.rs` | `MultiTimeframeObservation` |
| Top-down analysis with higher-frame reinforcement/veto | `analytics-core/src/hierarchy.rs` | `HierarchicalAnalyzer`, `conditioned_lower` |
| Deterministic discipline adapters (11) | `analytics-core/src/disciplines.rs` | `structure`, `hidden_state`, `bayesian`, `volatility`, `information`, `change_point`, `statistical`, `representation`, `nonlinear`, `bayesian_online`, `rough_volatility` |
| Cross-scale categorical dependence, return transfer entropy, and circular-shift diagnostic | `analytics-core/src/cross_scale.rs` | `reconstruct_multiscale`, `measure_dependency` |
| Six-engine market reverse-engineering lab | `analytics-core/src/research_lab.rs` | `run_lab`, agent tool `reverse_engineer_market` |
| Deterministic NEURO-MARKET primitives (masked reconstruction, signatures, similarity) | `analytics-core/src/neuro_market.rs` | `representation` discipline |
| Transfer entropy, multiresolution Haar, Hurst/multifractal, particle uncertainty, BOCPD, EGARCH, empirical EVT, split conformal | `analytics-core/src/research_methods.rs` | deterministic estimators; multi-frame research report includes per-frame results |
| Fixed-kernel Hawkes-style event clustering | `analytics-core/src/complexity_methods.rs` | Candle-return `hawkes_from_returns` and timestamped large-trade `hawkes_from_trades`; no point-process parameter fitting |
| Participant simulation, participant/dealer proxies, cross-market TE | `analytics-core/src/market_mechanics.rs` | `simulate_participants`, `estimate_participant_mix`, `estimate_dealer_state`, `cross_market_transfer_entropy` |
| Hierarchical coupling of the seven Markov engines | `crates/hierarchical-intelligence` | `analyze_markov_hierarchy` tool |
| Strategy Intelligence Framework: per-chart policies, unified pipeline, discovery | `analytics-core/src/strategy_intelligence.rs` | `unify_opportunities` tool |
| Market Opportunity Memory | `analytics-core/src/opportunity_memory.rs`, migration `0024/0025` | `OpportunityMemory` core + `POST/GET /analytics/opportunities`, `/settle` |
| Five-stage opportunity scanner and setup proposals | `analytics-core/src/opportunity_scanner.rs` | `scan_instrument`, `SetupProposal` |
| Chronological validation with ablations, regimes and costs | `analytics-core/src/validation.rs` | `compare_hierarchies`, `validate_history` example, `cargo xtask validate-hierarchy` |
| Same-split deterministic discipline competition | `analytics-core/src/validation.rs` | `compare_disciplines`, `cargo xtask validate-hierarchy --all-disciplines` |
| Fixed regime-conditioned evidence weighting | `analytics-core/src/regime_ensemble.rs` | Optional diagnostic in the master market conclusion; weights are policy constants, not learned or calibrated |
| Outcome recording and drift/promotion gate | `analytics-core/src/continuous_learning.rs`, migration `0023` | `POST /analytics/predictions`, `/settle`, `GET /analytics/drift` |
| Agent tools | `ai-agent/src/tools.rs`, `modes.rs` | `analyze_multiscale`, `analyze_heatmap`, `reverse_engineer_market`, `analyze_markov_hierarchy`, `unify_opportunities`, `kronos_forecast`, `fit_hierarchical_hmm` |
| HTTP and shell | `api-gateway/src/multiscale_routes.rs`, `analytics_routes.rs`, `kronos_routes.rs`, `frontend/app/app.js` | `GET /scan/multiscale`, `/analytics/*`, `GET /kronos/forecast`, **Core scan** button, chart overlays |
| Public Deribit options context | `market-data/src/deribit_options.rs`, `api-gateway/src/market_data.rs` | BTC/ETH option chains in `analyze_market_conclusion`; open interest is delayed eight hours and dealer fields remain proxies |
| Cross-instrument information network | `analytics-core/src/complexity_methods.rs`, `analytics-core/src/advanced_research.rs`, `api-gateway/src/market_network_routes.rs` | `GET /market-network?symbols=BTCUSDT,ETHUSDT&timeframe=1h` returns transfer-entropy edges plus empirical copula, random-matrix, and spectral graph diagnostics; these are dependence summaries, not causal evidence |
| Deterministic lagged causal-candidate screen | `analytics-core/src/causal_discovery.rs`, `api-gateway/src/market_network_routes.rs` | `GET /causal-network`; bounded Fisher-z conditional-independence tests over aligned returns produce lagged candidate edges, without training or fitted parameters; observational edges are not causal proof |
| Market State Discovery Engine | `analytics-core/src/market_state_discovery.rs`, `analytics-core/src/research_lab.rs` | `research_lab.market_state_discovery` reports fixed-rule state labels, adjacent-timeframe relationships, configured UTC session ranges, candle-derived auction observations, historical state transitions with chronological holdout comparison, and price zones; included in `analyze_market_conclusion` and automatic thesis evidence |
| Optional Alpaca historical candles | `market-data/src/external_candles.rs`, `market-data/src/window.rs` | `ALPACA:<stock-symbol>` using the free IEX feed; crypto pairs are live-stream-only in this integration; configure `ALPACA_API_KEY` and `ALPACA_API_SECRET`; IEX coverage and free historical limits apply |
| Optional OANDA historical candles | `market-data/src/external_candles.rs`, `market-data/src/window.rs` | `OANDA:<pair>` using the free practice API; configure `OANDA_API_TOKEN` and optionally `OANDA_ACCOUNT_ID` for instrument discovery; quote counts are not treated as traded volume |
| External live market data | `market-data/src/external_streams.rs`, `market-data/src/bus.rs`, `api-gateway/src/ws.rs` | Alpaca stock IEX trades/BBO quotes and Alpaca crypto trades/quotes/order-book stream are available on `/ws/ticks`, `/ws/quotes`, and `/ws/orderbook`; active WebSocket subscriptions are reference-counted and released on disconnect. OANDA streams broker pricing/liquidity levels to `/ws/quotes` (up to 4 updates/s), not individual trades or a consolidated FX book. Closed candles remain bounded REST polls (30s–10m); no missing data is synthesized |
| Multi-provider historical scan universe | `api-gateway/src/scan_routes.rs`, `market-data/src/scanner.rs`, `market-data/src/external_candles.rs` | `/scan` combines active Binance listings, Alpaca tradable equities, account-scoped OANDA currency instruments, and optional `MARKET_SCAN_SYMBOLS`; listing/fetch failures are reported |

## Additional deterministic quantitative research methods

These 15 methods were added or connected as bounded research outputs. Per-frame
results are attached to `research_lab::LabFrameReport.advanced` and therefore
travel with `run_lab` consumers; adjacent-frame comparisons are attached to
`LabReport.cross_scale_advanced`. Cross-instrument reports extend
`GET /market-network`. None changes directional consensus, promotes a setup,
or authorizes execution.

| # | Method | Implementation and boundary |
|---:|---|---|
| 1 | Koopman-inspired dynamics | Two-state finite-window DMD estimate of return and absolute-return dynamics; not a validated forecast. |
| 2 | Path signatures | Bounded level-two signature over return, candle range, and OHLCV imbalance proxies. |
| 3 | Topological data analysis | Delay-embedded H0 persistence and one-scale graph cycle rank; not a full persistent H1 barcode. |
| 4 | Optimal transport | Empirical one-dimensional Wasserstein shift between adjacent chronological return windows; no significance test. |
| 5 | Symbolic regression | Six fixed candidate expressions, coefficients estimated on a chronological training segment, and a later holdout; no multiple-testing correction or cost model. |
| 6 | Model predictive control | Three-step fixed-grid hypothetical exposure plan with a higher-frame directional constraint; never an order or execution input. |
| 7 | Recurrence quantification | Existing `complexity_methods::recurrence_quantification` reused on a fixed delay embedding. |
| 8 | Survival analysis | Empirical Kaplan-Meier-style time-to-large-return event summary with the current spell right-censored; not a calibrated forecast. |
| 9 | Game-theoretic proxy | Conditional next-return table by candle buy/sell-volume imbalance; it cannot identify participants or strategic behavior. |
| 10 | Fractional differentiation | Fixed order and truncation applied to trailing returns; no order selection or long-memory claim. |
| 11 | Stochastic-volatility / jump diagnostics | AR(1) squared-return variance proxy and realized-versus-bipower variation; not a fitted stochastic-volatility model. |
| 12 | Copula dependence | Pairwise rank correlation and empirical 10% tail co-exceedance on aligned cross-instrument returns. |
| 13 | Cross-scale dependence geometry | Adjacent timeframe tail co-exceedance and Fisher-Rao distance, using exact interval alignment and aggregation of lower-frame log returns. |
| 14 | Random Matrix Theory | Correlation eigenvalues and a Marchenko-Pastur reference edge; serial dependence and small panels limit interpretation. |
| 15 | Spectral graph analysis | Laplacian connectivity and degree centrality over the symmetrized transfer-entropy network; edge bias remains. |

Methods have minimum-sample requirements and bounded windows. Missing or
insufficient input yields an omitted result, not a fabricated estimate. The
reports are descriptive and exploratory; they do not establish an edge.

## Existing statistical models

| Discussion item | Where | Exposed as |
|---|---|---|
| Hierarchical/coupled hidden states and switching state-space | `analytics-core/src/hierarchical_state_space.rs` | `analyze_coupled_states`, `switching_kalman` |
| EM-trained hierarchical HMM (higher state conditions lower transitions) | `crates/hierarchical-intelligence/src/hierarchical_hmm.rs` | `fit_hierarchical_hmm`, agent tool `fit_hierarchical_hmm`; user chose to retain this existing fitting capability |
| Options positioning and dealer behaviour | `analytics-core/src/options_positioning.rs` | `analyze_positioning` from a supplied chain |
| Rough volatility | `analytics-core/src/complexity_methods.rs` | `rough_volatility` |
| Full transfer-entropy market network | `analytics-core/src/complexity_methods.rs` | `market_network`, exposed through `GET /market-network` |
| Fractal/multifractal and recurrence quantification | `analytics-core/src/complexity_methods.rs` | `multifractal_exponents`, `recurrence_quantification` |
| Market manipulation / liquidity engineering | `analytics-core/src/liquidity_forensics.rs` | `analyze_liquidity_forensics` |
| Strategy discovery with validation | `analytics-core/src/strategy_discovery.rs` | `validate_discovered_rules` |

These are not all wired into `analyze_market_conclusion`. Current new
non-learning metrics are surfaced by `research_lab.frame_reports`; cross-scale
transfer entropy is in `research_lab.cross_scale_dependencies`. The causal
candidate endpoint is separate from the conclusion pipeline and reports
conditional dependence only. Existing
HHSMM duration summaries exclude the right-censored current regime run and
report a conditional duration hazard.

The Market State Discovery Engine is a separate research lane in the master
conclusion and automatic thesis context. It labels completed-candle patterns
with fixed rules (including accumulation-like/distribution-like analogies),
relates neighboring timeframes, summarizes caller-configurable UTC sessions,
surfaces observed ranges and price zones, and compares historical state
transitions on a chronological holdout against persistence. Transition shares
and scores are descriptive, not calibrated probabilities. Session windows are
not DST- or exchange-calendar-aware; OHLCV-derived sweeps, acceptance, volume
imbalance, and VWAP do not establish participant intent or manipulation.
Thesis checks must cite this lane and use its zones only as context; its state
labels cannot independently create or redirect a setup.

Run the discipline competition against stored candle history with:

```sh
cargo xtask validate-hierarchy --symbol BTCUSDT \
  --timeframes 1h,15m,5m --from 2026-01-01 --to 2026-06-01 \
  --all-disciplines
```

It applies the same chronological split, embargo, cost assumption and ladder
variants to each registered deterministic discipline. It reports comparisons
only; it does not select, promote, or suspend an engine.

The master conclusion also includes an optional fixed-weight fusion diagnostic
when the finest frame has at least 120 completed candles. It classifies the
current regime using only closed candles, applies transparent constant
source/regime weights, and reports a signed score rather than a probability.
This is a research heuristic, not a validated ensemble, and it cannot override
the statistical hierarchy or authorize a setup.

## Deliberately not implemented

No new neural or learned architecture is being added: no Mamba, trainable
Transformer/cross-timeframe attention, TCN/CNN, VAE/self-supervised training,
learned mixture-of-experts gate, or GNN. Existing pretrained Kronos inference
and existing market-data fitting (MS-AR and the separately callable
Baum-Welch HMM tool) remain because the user explicitly chose to keep existing
fitting. No new parameter fitting is used for Hawkes-style diagnostics,
particle estimates, tail estimates, or conformal intervals. The lagged
conditional-independence screen is a deterministic causal-candidate graph, not
a complete probabilistic DBN: it does not identify unobserved confounders,
guarantee causal orientation, fit conditional probability tables, or provide
multiple-testing correction.

## Zero-budget multi-asset data boundary

The current live integrations do not provide institutional-grade streaming
depth across all nine target markets. Alpaca's stock stream is IEX-scoped and
provides trades plus best quotes, not consolidated Level 2. Alpaca crypto
provides a provider-specific order book. OANDA provides broker-specific FX
prices and liquidity levels, not executed-trade ticks or a consolidated FX
book. Its pricing stream is capped at four updates per second per instrument.
Free macro sources such as FRED, Treasury, EIA, and CFTC are useful for
reference or periodic positioning data, but do not replace live traded
instrument depth for bonds, commodities, indices, options, or futures.

This is a provider-availability and licensing boundary, not a feature that can
be closed by synthesizing data. Historical downloads and free developer access
also do not automatically grant commercial display or redistribution rights.

## Status of the 18 proposed techniques

| # | Technique | Status under the no-new-learning scope |
|---:|---|---|
| 1 | Hierarchical HMM / HSMM | Separate HMM fitting and empirical HSMM duration summaries exist; not one jointly fitted hierarchical semi-Markov model. Existing fitting retained by user choice. |
| 2 | BOCPD | Fixed-parameter Gaussian-mean run-length diagnostic, available per timeframe. |
| 3 | Particle filters | Fixed-parameter local-level filter with posterior uncertainty, available per timeframe; not nonlinear multi-regime tracking. |
| 4 | MS-AR | Existing per-regime regression is retained; not a new fully probabilistic switching-AR inference engine. |
| 5 | Mamba | Excluded: learned neural state-space model. |
| 6 | Hierarchical Transformer | Excluded as a new learned feature. Pretrained Kronos remains an optional, independent per-frame forecast; it is not joint cross-timeframe conditioning. |
| 7 | TCN / dilated CNN | Excluded: learned neural model. |
| 8 | VAE / self-supervised representation learning | Excluded: learning/training. Existing fixed market signatures are deterministic, not a VAE. |
| 9 | Mixture of Experts | No learned gate or regime-trained experts. A fixed regime-conditioned evidence diagnostic is available; it is not an adaptive or calibrated MoE. |
| 10 | Hawkes processes | Fixed-kernel OHLC-return and exact trade-timestamp event-clustering diagnostics; size threshold is empirical, kernel parameters are fixed, and this is not a fitted or multivariate Hawkes model. |
| 11 | Wavelets | Multiresolution Haar energies available per timeframe; not an arbitrary-wavelet research suite. |
| 12 | Fractal / multifractal | Existing Hurst and generalized-Hurst diagnostics; significance and robustness limits remain. |
| 13 | Transfer entropy | Cross-timeframe and cross-market estimates with deterministic shift diagnostics; exploratory, not causal proof. |
| 14 | EVT | Empirical Hill tail-index summary on absolute returns; not a fitted tail forecast or jump-timing model. |
| 15 | Conformal prediction | One-step interval from historical rolling-naive residuals; nominal coverage is not guaranteed for dependent or drifting markets. |
| 16 | GNN | Excluded: learned graph model. Existing transfer-entropy market network is a deterministic graph diagnostic, not a GNN. |
| 17 | Dynamic Bayesian Networks / causal discovery | A bounded, deterministic lagged conditional-independence candidate graph is exposed at `/causal-network`; it uses no training, but is not a complete probabilistic DBN or proof of causality. |
| 18 | Probabilistic ensembles | Fixed regime-conditioned evidence weighting and separate empirical calibration are available; no calibrated regime-conditioned probability distribution or learned gate is claimed. |

## Pretrained neural inference (no training step)

- `crates/kronos-intelligence` loads the MIT-licensed pretrained Kronos-mini
  checkpoint (~16 MB) and Kronos-Tokenizer-2k (~16 MB) from `models/kronos` and
  implements the full forward pass in pure Rust: hierarchical token embedding,
  temporal embeddings, four Transformer blocks with RoPE, dual s1/s2 heads,
  dependency-aware cross-attention, the binary spherical tokenizer and
  deterministic argmax autoregressive generation.
- Exposed as the agent tool `kronos_forecast(symbol, timeframe, lookback?, horizon?)`.
  No training, Python runtime, GPU or external service is involved.
- The forecast is research output only. It is not validated for QUANTERA's
  instruments and is never a trading signal.

## Thesis-to-chart setup zones

After any accepted directional thesis, the agent writes three chart objects from
the finalized thesis numbers: a green `demand_zone` for entry, a pink
`supply_zone` for stop (reversed for shorts), and a green `demand_zone` for the
take-profit area. They are time-bounded filled rectangles, not full-width bands:
their price edges touch so the three zones read as one contiguous setup region,
they begin 15 minutes behind the current price area where the entry may be
reached, and they run forward according to the decision timeframe (4h for 5m
setups up to 21 days for daily/weekly), so a pending setup can mature hours or
days later. A stand-aside thesis draws nothing. A **pending** thesis is allowed: it keeps its
levels while price waits to reach the entry (optionally for a stated `wait_minutes`), and only its structural sanity is
checked because its target may sit outside the candles read so far. Old setup
zones are deleted when a new thesis supersedes them. Writes are best-effort and
carry provenance with the thesis confidence. The SMC skill now names the new
evidence tools and states that setup zones are auto-drawn, so the model stops
duplicating them with `create_drawing`.

The zones have a fixed width — six decision-timeframe bars behind and twenty-four ahead — so they do not grow into long forecast ribbons. They are always sent to the chart even when the AI layer is toggled off, so a refresh keeps them visible. The SMC skill no longer draws range/target hlines or a position tool; only the structure objects and the thesis zones remain.

Confidence is robust to provider formatting: any nested field whose name
contains "confidence" is accepted as a number or percentage string, and when no
value is supplied Rust derives one from the cited check statuses instead of
rejecting the thesis. The Core Analytics prelude runs one canonical
`analyze_market_conclusion` report before the model speaks. The full report
remains in provenance, while a staged, byte-bounded projection is sent as
organized environment, location, confirmation and research context; focused
tools remain available for details. Other model-facing tool results are
compacted, and older complete exchanges are pruned while retaining the
original request, canonical brief and newest exchanges that fit the history
budget. This reduces repeated context without erasing audit evidence.
OpenAI-compatible tool results retain their function names for providers that
require them. The
thesis instruction requires reviewing `research_lab.frame_reports[].advanced`
and `research_lab.cross_scale_advanced`, using applicable findings and
limitations in its checks, and keeping these research metrics separate from
directional proof. Every directional thesis supplies entry, stop, and target
price zones; accepted levels are auto-drawn from the structured thesis. The
accepted thesis's narrative names the evidence engines used and an
`evidence_summary` trace entry records them, so the shell's step log shows the
work.

Conversational theses follow a staged research workflow: (1) establish
coarse-to-fine environment and conflicts from structure, state, regime, and
other reported evidence; (2) identify an observed, relevant location from
zones, sessions, profiles, and specialist reports; (3) inspect confirmation
and price response, distinguishing real trade-backed order flow from
candle-derived proxies; and (4) only then choose directional, pending, or
stand-aside with grounded entry, stop, and target levels. The thesis must
include source-backed `environment`, `location`, and `confirmation` checks as
well as the Market State Discovery check. Unavailable evidence remains
`unknown`; it is not confirmation. The workflow does not assume gamma exposure
or participant intent without an explicit supporting report.

## Automatic watchlist thesis engine (no AI)

A background task in `api-gateway/src/auto_thesis.rs` scans every enabled watch
monitor every 60 seconds using only closed candles already in memory, generates
pending setups with `crates/auto-thesis`, stores them in migration `0026`, draws
their zones for the owning user, settles them as price reaches the entry/stop/
target or the pending window expires, and removes their zones when the use is
over. Their evidence includes the per-frame and cross-scale advanced research
reports as exploratory context, while entry/stop/target zones remain the
scanner's explicit setup levels. It also receives Market State Discovery state,
hierarchy, session, auction, price-zone, and transition summaries as
descriptive context, never as standalone signals. `GET/POST /auto-setups` lists or forces a
scan; the watchlist pane shows the pending setups. No LLM is involved.

## Not implemented (deliberate)

- **Training neural networks locally.** The choice was to use pretrained
  weights and deterministic encoders, not to train on this machine. Future
  work could train a dedicated model, but it is not required to use the neural
  feature.
- **Universal live multi-broker scanner across Forex/equities.** Historical
  scans discover active Alpaca/IEX equities and the configured OANDA account's
  currency instruments; `MARKET_SCAN_SYMBOLS` remains available for manual
  additions. Namespaced chart/bot feeds now poll completed candles over REST
  (30 seconds to 10 minutes by timeframe); these are not provider WebSocket
  streams.
  Alpaca's free feed is IEX-only and its free historical entitlement is
  limited to recent data; OANDA discovery requires a v20 practice account,
  token, and account id.
  These adapters do not provide aggressor-side volume, so delta/tick tools
  remain unavailable.
  OANDA's quote-count field is discarded rather than represented as traded
  volume; Alpaca volume is real IEX share volume, but not a consolidated tape.
- **Full agent-based market simulation as a live signal.** The four-class
  simulation is a research instrument; it is not fitted to a venue or used to
  make decisions.
- **Live options/dealer positioning.** Deribit public option chains are
  fetched for BTC/ETH and exposed as context. Open interest is delayed eight
  hours; this is not live dealer positioning or an actual dealer book.
- **Automatic execution from Core Analytics findings.** Setups remain proposals
  behind strategy rules and the existing risk/live gate.
- **Promoted multiscale signal.** Validation does not support promotion
  (`docs/65`).

## Validation outcome

- Aggregate: no hierarchy variant consistently beats a single-timeframe
  baseline across five independent instruments.
- Post-hoc ranging-market hidden-state benefit survived a two-instrument
  holdout but **failed on an untouched older time window**.
- Every variant is net-negative after a 10 bps round-trip cost; slippage is not
  modelled. No trading edge is claimed.

Any future trading-edge claim must preserve all six safeguards:

1. Specify and freeze the strategy before evaluating it.
2. Include realistic transaction costs, and model slippage rather than assuming
   the spread or fee estimate is sufficient.
3. Use chronological, genuinely unseen data with leakage controls.
4. Compare against simple baselines and test robustness across instruments,
   periods, and regimes.
5. Report uncertainty and account for multiple testing and selection bias.
6. Forward-test in paper mode before risking capital.

The current validation evidence does not meet these safeguards: slippage is
not modeled and forward paper testing is not established by the reported
historical comparisons.

## Running locally

```
cargo build -p api-gateway
DATABASE_URL=postgresql://macbook@127.0.0.1:5432/ai_trading \
BIND_ADDR=127.0.0.1:8080 MARKET_FEED=binance RUN_MIGRATIONS=true \
target/debug/api-gateway
node frontend/dev-proxy.js 3000
```

Open http://127.0.0.1:3000. The scan panel's **Core scan** button calls
`GET /scan/multiscale` with a 4H/1H/15M/5M ladder and injects any proposed
entry/stop/target overlays into the next chart scene.

Hosting is intentionally left to the account owner. No Hostless configuration
was changed during this implementation pass.
