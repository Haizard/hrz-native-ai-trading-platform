# Phase 3 - Master Fusion + Risk / Decision Policy

Status: **IMPLEMENTED** (unit-tested; no DB dependency)

## Objective
Fuse slave reports into a single master decision with strict no-trade defaults and risk vetoes.

## Scope
- Decision policy only (paper decision engine). No live execution.

## Files
- [x] `crates/platform-algo/src/fusion.rs` (policy + risk rules live here; no separate `policy.rs`/`risk.rs` needed)
- [x] `crates/platform-algo/src/config.rs` (`PlatformBotConfig.fusion` carries the configurable policy)

## Tasks
- [x] Map `SlaveReport` -> `ensemble_intelligence::Evidence` categories/weights.
- [x] Use `ensemble_intelligence::fuse()` for base proposal.
- [x] Apply hard rules after fusion:
  - [x] HTF/LTF conflict => `WAIT` (coarse `1d/4h/1h` vs fine `15m/5m` bias check).
  - [x] Full LTF trigger requirement (explicit fine-frame finding in proposed direction at/above `min_ltf_trigger_strength`).
  - [x] Conflict => `WAIT`/`NO_TRADE` (ensemble disagreement + HTF/LTF conflict).
  - [x] Missing required slave / bad data quality => degrade or `WAIT` (total quorum + per-category quorum + no-voting-data gate).
  - [x] Volatility/toxicity/risk veto => `NO_TRADE`.
  - [x] Kronos/research-lab cannot vote (vote_eligible=false + category guard ignores them even if misconfigured).
- [x] Add quorum/weight config by slave category (`CategoryWeights`, `CategoryQuorum`; defaults model=1.0/concept=0.9/setup=0.8/orderflow=1.1, quorum model>=1).
- [x] Emit explainable `MasterDecision` (used/ignored/disagreements/reasons; audit includes weights, counts, HTF/LTF bias, LTF trigger, veto reasons).
- [x] Unit tests: no reports, kill switch, aligned agreement, veto, total quorum, missing data, HTF/LTF conflict, missing LTF trigger, category quorum, category weights, context slaves ignored.

## Exit criteria
- Deterministic decisions from fixture slave reports.
- No-trade is default under uncertainty.
- Decision audit contains full reasoning.

## Notes / log
- 2026-12-24: Added `crates/platform-algo/src/fusion.rs` (`fuse_reports`, `FusionPolicy`) using `ensemble_intelligence::fuse()` plus quorum, HTF/LTF conflict guard, veto/kill-switch/data-quality handling. Tests pass.
- 2026-12-24: Extended fusion with category weights, per-category quorum, explicit LTF trigger requirement, full audit payload, and 11 fixture unit tests. `PlatformBotConfig.fusion` makes the policy configurable; `analyze_symbol` uses it and `analyze_symbol_with_policy` allows override.
