# Phase 7 - Hardening / Observability

Status: **NOT STARTED**

## Objective
Make the platform algo bot reliable, observable, and safe to operate.

## Scope
- Metrics, alerts, replay, audits, failure handling, performance.

## Files (planned)
- [ ] `crates/platform-algo/src/metrics.rs`
- [ ] `crates/platform-algo/src/replay.rs` (optional)
- [ ] `docs/platform-algo/RUNBOOK.md`

## Tasks
- [ ] Metrics: run duration, slave latency/failures, decision counts, WAIT/NO_TRADE reasons, PnL/drawdown, order rejects.
- [ ] Alerts: kill-switch triggered, daily loss limit, stale data, slave outage, execution failures.
- [ ] Replay tool: rerun a stored run/symbol from recorded inputs for audit.
- [ ] Dashboard/API summary for latest run and slave health.
- [ ] Load/perf test: watchlist size vs 5-min budget.
- [ ] Failure drills: exchange timeout, missing candles, partial slave failure, DB write failure.
- [ ] Runbook for operator actions (pause/kill/recover).

## Exit criteria
- Operators can see why bot traded or did not trade.
- Known failure modes are contained and alerted.
- Replay/audit is possible for decisions.

## Notes / log
- 
