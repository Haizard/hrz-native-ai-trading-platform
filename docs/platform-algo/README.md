# Platform Algo Bot - Phase Tracker

Master spec: `../67-PLATFORM-ALGO-BOT.md`

Goal: platform-owned algo bot (master) + top-down slave analysts (all models/concepts) running every 5 minutes, paper-first.

## Status

| Phase | File | Status |
|---|---|---|
| 0 | `PHASE-0-DESIGN-SPEC.md` | DONE |
| 1 | `PHASE-1-CONTRACTS-DB-CONFIG.md` | IN PROGRESS (contracts/db/config done; DB integration test pending) |
| 2 | `PHASE-2-SLAVE-RUNNER-TOPDOWN.md` | IN PROGRESS (runner + all slave adapters scaffolded/compiling; data wiring pending) |
| 3 | `PHASE-3-MASTER-FUSION-RISK.md` | IN PROGRESS (fusion module + basic HTF/LTF/veto/quorum rules done) |
| 4 | `PHASE-4-PAPER-EXECUTION-BRIDGE.md` | IN PROGRESS (paper executor + ledger wired) |
| 5 | `PHASE-5-SCHEDULER-UNIVERSE-OPS.md` | IN PROGRESS (run-once + env-driven 5-min scheduler, disabled by default) |
| 6 | `PHASE-6-LIVE-MODE-GATED.md` | NOT STARTED |
| 7 | `PHASE-7-HARDENING-OBSERVABILITY.md` | NOT STARTED |

## Global rules

- Reuse existing multiscale system (`MultiTimeframeObservation`, hierarchy) - do not rebuild.
- Every slave does its own top-down analysis (coarse -> fine).
- Include all concept families (one top-down report per family).
- No LLM in trading loop.
- No trade on conflict / bad data / risk breach (`WAIT`/`NO_TRADE`).
- Platform capital isolated from user bots.
- Kronos + research-lab are non-voting context only.

