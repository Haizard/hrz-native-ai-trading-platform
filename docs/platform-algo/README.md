# Platform Algo Bot - Phase Tracker

Master spec: `../67-PLATFORM-ALGO-BOT.md`

Goal: platform-owned algo bot (master) + top-down slave analysts (all models/concepts) running every 5 minutes, paper-first.

## Status

| Phase | File | Status |
|---|---|---|
| 0 | `PHASE-0-DESIGN-SPEC.md` | DONE |
| 1 | `PHASE-1-CONTRACTS-DB-CONFIG.md` | DONE (DB-backed integration test in `platform_algo_flow` on server) |
| 2 | `PHASE-2-SLAVE-RUNNER-TOPDOWN.md` | DONE (all adapters + deep real-tick orderflow + gateway tape wiring) |
| 3 | `PHASE-3-MASTER-FUSION-RISK.md` | DONE (category weights/quorum, HTF/LTF conflict + LTF trigger, veto, tests) |
| 4 | `PHASE-4-PAPER-EXECUTION-BRIDGE.md` | DONE (paper executor + ledger wired) |
| 5 | `PHASE-5-SCHEDULER-UNIVERSE-OPS.md` | DONE (admin authZ, ops routes, overlap/symbol limits, persisted-config scheduler; server deploy verification pending) |
| 6 | `PHASE-6-LIVE-MODE-GATED.md` | IN PROGRESS (gated framework; real send fail-closed) |
| 7 | `PHASE-7-HARDENING-OBSERVABILITY.md` | DONE (code/tests complete; server deploy + live alert verification pending) |

## Global rules

- Reuse existing multiscale system (`MultiTimeframeObservation`, hierarchy) - do not rebuild.
- Every slave does its own top-down analysis (coarse -> fine).
- Include all concept families (one top-down report per family).
- No LLM in trading loop.
- No trade on conflict / bad data / risk breach (`WAIT`/`NO_TRADE`).
- Platform capital isolated from user bots.
- Kronos + research-lab are non-voting context only.

