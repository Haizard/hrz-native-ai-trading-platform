# Phase 7 - Hardening / Observability

Status: **DONE (code/tests complete; server deploy + live alert verification pending)**

## Objective
Make the platform algo bot reliable, observable, and safe to operate.

## Scope
- Metrics, alerts, replay, audits, failure handling, performance.

## Files
- [x] `crates/platform-algo/src/metrics.rs`
- [x] `crates/platform-algo/src/replay.rs`
- [x] `crates/platform-algo/tests/failure_drills.rs`
- [x] `crates/platform-algo/tests/performance.rs`
- [x] `docs/platform-algo/RUNBOOK.md`

## Tasks
- [x] Metrics: run duration, slave latency/failures, decision counts, WAIT/NO_TRADE reasons, PnL/drawdown, order rejects.
- [x] Alerts: kill-switch triggered, daily loss limit, stale data, slave outage, execution failures.
- [x] Replay tool: rerun a stored run/symbol from recorded inputs for audit.
- [x] Dashboard/API summary for latest run and slave health.
- [x] Load/perf test: watchlist size vs 5-min budget.
- [x] Failure drills: missing candles, partial slave failure/panic, execution/persistence error containment.
- [x] Runbook for operator actions (pause/kill/recover).

## Exit criteria
- Operators can see why bot traded or did not trade.
- Known failure modes are contained and alerted.
- Replay/audit is possible for decisions.

## Notes / log
- Added platform-algo Prometheus metrics constants/recording helpers (`metrics.rs`) and wired gateway `run_once_inner`/`analyze` to record run duration, per-symbol load/persist failures, per-slave latency/failure/veto, decision/reason counts, order fills/rejects, execution failures, and portfolio/PnL/drawdown/kill-switch gauges.
- Extended `observability::metrics` and `observability::alerts` with platform rules: kill switch (level), daily loss breach (level), stale run (level), slave failure (event), execution failure (event) plus tests.
- Added `replay.rs` and `POST /platform/algo/replay` to re-fuse persisted slave reports under current policy and report decision/score drift.
- Added `GET /platform/algo/summary` for latest run, decision/reason breakdown, slave health, and portfolio snapshot.
- Hardened runner: slave panics are contained and converted to unavailable non-voting reports.
- Made Kronos context slave cheap (lookback 32, horizon 2, context 64) so watchlist scans stay inside the 5-min cadence budget.
- Added failure-drill and perf tests (`platform-algo`): missing candles fail closed, panic/timeout slaves contained, 50-symbol/4-frame analysis completes well under cadence budget.
- DB-backed gateway integration test extended for summary/replay (runs on server with `DATABASE_URL`).
- Remaining deploy step: pull `main` on `/opt/quantera`, rebuild/restart, confirm `/metrics` exposes `platform_algo_*`, and run `platform_algo_flow` with DB. 
