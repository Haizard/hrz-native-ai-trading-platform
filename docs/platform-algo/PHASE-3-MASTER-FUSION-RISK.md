# Phase 3 - Master Fusion + Risk / Decision Policy

Status: **IN PROGRESS** (basic fusion implemented)

## Objective
Fuse slave reports into a single master decision with strict no-trade defaults and risk vetoes.

## Scope
- Decision policy only (paper decision engine). No live execution.

## Files (planned)
- [ ] `crates/platform-algo/src/fusion.rs`
- [ ] `crates/platform-algo/src/policy.rs`
- [ ] `crates/platform-algo/src/risk.rs`

## Tasks
- [x] Map `SlaveReport` -> `ensemble_intelligence::Evidence` categories/weights.
- [x] Use `ensemble_intelligence::fuse()` for base proposal.
- [x] Apply hard rules after fusion:
  - [x] HTF/LTF conflict => `WAIT` (basic 4h/1h vs 15m/5m check).
  - [ ] Full LTF trigger requirement (explicit trigger signal).
  - [x] Conflict => `WAIT`/`NO_TRADE` (ensemble disagreement + HTF/LTF conflict).
  - [x] Missing required slave / bad data quality => degrade or `WAIT` (quorum + data gate).
  - [x] Volatility/toxicity/risk veto => `NO_TRADE`.
  - [x] Kronos/research-lab cannot vote (vote_eligible=false + ignored).
- [ ] Add quorum/weight config by slave category.
- [x] Emit explainable `MasterDecision` (used/ignored/disagreements/reasons).
- [x] Add basic unit tests (no reports, kill switch).
- [ ] Add unit tests for conflict, agreement, missing-data quorum, veto, HTF/LTF disagreement.

## Exit criteria
- Deterministic decisions from fixture slave reports.
- No-trade is default under uncertainty.
- Decision audit contains full reasoning.

## Notes / log
- 2026-12-24: Added `crates/platform-algo/src/fusion.rs` (`fuse_reports`, `FusionPolicy`) using `ensemble_intelligence::fuse()` plus quorum, HTF/LTF conflict guard, veto/kill-switch/data-quality handling. Tests pass.
