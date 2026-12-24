# Phase 2 - Slave Runner + Top-Down Adapters

Status: **IMPLEMENTED** (all adapters + real-tick orderflow math + gateway trade-tape wiring; per-adapter deterministic fixtures partially covered)

## Objective
Implement deterministic slave adapters. Each slave runs its own top-down analysis over the same `MultiTimeframeObservation` and returns a normalized `SlaveReport`.

## Scope
- Reuse existing multiscale/analytics code only.
- No scheduler and no execution.
- All concept families included.

## Files
- [x] `crates/platform-algo/src/runner.rs`
- [x] `crates/platform-algo/src/adapters/mod.rs`
- [x] `crates/platform-algo/src/adapters/disciplines.rs`
- [x] `crates/platform-algo/src/adapters/markov.rs`
- [x] `crates/platform-algo/src/adapters/concepts.rs`
- [x] `crates/platform-algo/src/adapters/orderflow.rs`
- [x] `crates/platform-algo/src/adapters/scanner.rs`
- [x] `crates/platform-algo/src/adapters/research.rs`
- [x] `crates/platform-algo/src/adapters/kronos.rs` (optional, non-voting)

## Tasks
- [x] Build shared analysis service loader path (`platform_algo::service::analyze_symbol` + gateway endpoint loads ladder candles via `WindowService`).
- [x] Implement discipline slaves via `analytics_core::analyze_hierarchy(...)`: structure, hidden_state, bayesian, volatility, information, change_point, statistical.
- [x] Implement Markov slave via `hierarchical_intelligence::analyze_hierarchy(...)`.
- [x] Implement scanner/setup slave via `analytics_core::opportunity_scanner::scan_instrument(...)`.
- [x] Implement research-lab slave via `analytics_core::research_lab::run_lab(...)` (non-voting).
- [x] Implement Kronos slave via `kronos_intelligence` (non-voting, optional).
- [x] Implement concept slaves for ALL families (one report per family): smc, price_action, chart_patterns, candles, volume, session, harmonics, fib, supply_demand, order_flow, econ.
- [x] Implement microstructure slaves (real-data aware): footprint/imbalance, absorption, delta/cvd, vpin, liquidity/sweeps/zones using `analytics_core::{footprint,imbalance,absorption,delta,cvd,vpin,liquidity}` per frame, with real trade ticks only and honest `unknown`/non-voting when ticks are missing.
- [x] Gateway loads real trade ticks from the live tape per timeframe window (`load_trades`) and passes them to `analyze_symbol` for both `GET /platform/algo/analyze` and `run-once`/scheduler runs.
- [x] Normalize outputs to `SlaveReport` + `ensemble_intelligence::Evidence`.
- [x] Mark unavailable/timeout slaves explicitly (never neutral fake data).
- [x] Add basic roster test (`includes_all_concept_families`).
- [ ] Add deterministic fixture tests per adapter (orderflow has 6 fixture tests; other adapters exercised by pipeline/service tests but not individually pinned).

## Exit criteria
- Given candles/inputs, runner returns reports for all enabled slaves.
- Every slave report includes per-frame findings + cross-frame context + limitations/data quality.
- Concept families all represented.

## Notes / log
- 2026-12-24: Added `runner.rs` and adapters for disciplines, markov_hierarchy, scanner_setup, research_lab, all 11 concept families, and 5 orderflow/microstructure slaves. `cargo check -p platform-algo` and `cargo test -p platform-algo` pass.
- 2026-12-24: Added `adapters/kronos.rs` (non-voting) and `service::analyze_symbol()`. Added gateway endpoint `GET /platform/algo/analyze?symbol=BTCUSDT&ladder=4h,1h,15m,5m&lookback=200` which loads candles from `WindowService` and returns a `MasterDecision`. Orderflow slaves remain honest (unavailable without real trade ticks); deep per-slave math still pending.
- 2026-12-24: Deep orderflow adapters implemented with real trade ticks, VPIN toxic-flow veto, and 6 fixture tests (missing ticks, footprint buy/sell imbalance, delta/CVD aggressor flow, VPIN veto, absorption, liquidity levels). Gateway now reads per-timeframe trade windows from `WindowService::trades` (live tape retention limits older frames, which report unavailable rather than neutral).
