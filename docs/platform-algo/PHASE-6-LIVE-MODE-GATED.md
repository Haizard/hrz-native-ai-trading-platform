# Phase 6 - Live Mode (Gated)

Status: **NOT STARTED**

## Objective
Enable live execution for the platform algo bot using platform-owned venue credentials, behind strict gates.

## Scope
- Live mode only after paper stability.
- Platform-owned capital/account only.

## Files (planned)
- [ ] `crates/platform-algo/src/live_executor.rs`
- [ ] `crates/db/migrations/0029_platform_algo_live.sql` (if needed)
- [ ] `crates/api-gateway/src/platform_algo_routes.rs` (live controls)

## Tasks
- [ ] Configure platform venue credential source (env/secret manager/db ref, no user accounts).
- [ ] Wire to existing trading-engine venue adapters + risk gate.
- [ ] Enforce venue opt-in/health/capability checks.
- [ ] Add live kill switch, notional caps, daily loss cap, max orders/min.
- [ ] Idempotent client order IDs and reconciliation.
- [ ] Manual "arm live" step + explicit confirmation.
- [ ] Dry-run/live-shadow comparison report before full enable.

## Exit criteria
- Live orders only when explicitly armed and all gates pass.
- Kill switch/reconciliation works.
- Complete audit trail for every live decision/order/fill.

## Notes / log
- 
