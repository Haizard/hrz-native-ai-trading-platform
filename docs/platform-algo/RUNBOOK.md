# Platform Algo Bot Runbook

Scope: platform-owned paper algo bot (`platform-master`) exposed via `/platform/algo/*`.

## Preconditions

- DB migrations applied (`0027_platform_algo_bot.sql`, `0028_platform_algo_orders.sql`).
- Platform admin configured (fail-closed):
  - `PLATFORM_ALGO_ADMIN_TOKEN=<secret>` for script/operator bearer auth, and/or
  - `PLATFORM_ALGO_ADMIN_EMAILS=ops@example.com,...` for session-JWT operator accounts.
- Scheduler (optional): `PLATFORM_ALGO_ENABLED=true`.
- Optional tuning:
  - `PLATFORM_ALGO_VENUE=binance`
  - `PLATFORM_ALGO_SYMBOLS=BTCUSDT,ETHUSDT,SOLUSDT` (bootstrap fallback only)
  - `PLATFORM_ALGO_LADDER=4h,1h,15m,5m`
  - `PLATFORM_ALGO_CADENCE_SEC=300`
  - `PLATFORM_ALGO_MAX_SYMBOLS=50`
  - `PLATFORM_ALGO_PAPER_CAPITAL=10000`
  - `PLATFORM_ALGO_FEE_BPS=5`
  - `PLATFORM_ALGO_SLIPPAGE_BPS=2`

All `/platform/algo/*` routes require `Authorization: Bearer <PLATFORM_ALGO_ADMIN_TOKEN>` (or an allowlisted session JWT). Missing/invalid credentials return 401/403; missing server config returns 503.

## Normal operations

Check status/health:

```bash
curl -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  https://<host>/platform/algo/status
```

Dashboard summary (latest run, decision reasons, slave health, positions, PnL):

```bash
curl -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  "https://<host>/platform/algo/summary?venue=binance&limit=50"
```

Manual one-shot run (persisted paper cycle):

```bash
curl -X POST -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"symbols":["BTCUSDT","ETHUSDT"],"ladder":"4h,1h,15m,5m","lookback":200,"persist":true}' \
  https://<host>/platform/algo/run-once
```

Inspect decisions/orders/positions:

```bash
curl -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" "https://<host>/platform/algo/decisions?venue=binance&limit=100"
curl -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" "https://<host>/platform/algo/orders?venue=binance&limit=100"
curl -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" "https://<host>/platform/algo/positions?venue=binance&limit=100"
curl -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" "https://<host>/platform/algo/slaves/health?venue=binance"
```

## Admin performance dashboard (operator-only)

A standalone admin page is served at `/platform-admin` (linked from the
workstation top nav only when `/platform/algo/whoami` accepts the session):

- Shows bot status/mode/venue/kill switch, equity and realized PnL KPIs, equity
  curve, daily PnL bars, open/closed positions, symbol performance, exit
  reasons, decision mix (`reason_breakdown`), slave health, run history, and
  recent orders.
- Signs in through `POST /auth/login` and stores the same `atp.token` the
  workstation shell uses.
- Every data route it calls is guarded server-side by `PlatformAdmin`
  (401 missing/invalid bearer, 403 non-operator, 503 unconfigured). The static
  shell itself contains no platform data, so a non-operator only sees an
  access-denied prompt.
- The platform owner account `haithammisape@gmail.com` is always on the
  operator allowlist (`DEFAULT_PLATFORM_OWNER_EMAIL` in
  `platform_algo_routes.rs`), alongside any `PLATFORM_ALGO_ADMIN_TOKEN` /
  `PLATFORM_ALGO_ADMIN_EMAILS` entries.

Underlying aggregate endpoint (same fail-closed auth as every other operator
route):

```bash
curl -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  "https://<host>/platform/algo/performance?bot_id=<bot-uuid>"
curl -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  "https://<host>/platform/algo/whoami"
```

## Pause / kill / recover

Pause (stops new entries; exits/risk management still run on future bars):

```bash
curl -X POST -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"venue":"binance","reason":"operator pause"}' \
  https://<host>/platform/algo/pause
```

Kill switch (hard stop; blocks new entries and marks bot killed):

```bash
curl -X POST -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"venue":"binance","enabled":true,"reason":"incident"}' \
  https://<host>/platform/algo/kill-switch
```

Resume (clears kill switch and sets bot active):

```bash
curl -X POST -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"venue":"binance","reason":"incident resolved"}' \
  https://<host>/platform/algo/resume
```

## Why did it not trade?

Check in this order:

1. `GET /platform/algo/summary` — `reason_breakdown` shows dominant `WAIT`/`NO_TRADE` causes.
2. `GET /platform/algo/decisions` — per-symbol `explanation`, `disagreements`, `used_sources`, `ignored_sources`.
3. `GET /platform/algo/slaves/health` — unavailable/veto-heavy slaves.
4. `GET /platform/algo/status` — `kill_switch`, bot `status`, `run_active`.
5. Metrics (`/metrics`): `platform_algo_decisions_by_reason_total`, `platform_algo_slave_failures_total`, `platform_algo_order_rejects_total`, `platform_algo_execution_failures_total`, `platform_algo_last_run_timestamp_seconds`.

Common reason codes:
- `kill_switch` — bot kill switch engaged.
- `veto` — hard veto (e.g. orderflow VPIN toxicity).
- `quorum` / `category_quorum` — not enough independent evidence.
- `htf_ltf_conflict` — higher/lower timeframe disagreement.
- `missing_ltf_trigger` — no lower-timeframe trigger.
- `no_data` — no usable voting reports (missing candles/ticks/slave failures).
- `wait` — neutral/indecisive.
- `signal` — BUY/SELL.

## Replay / audit

Re-fuse stored slave reports for a run+symbol under the current fusion policy:

```bash
curl -X POST -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"run_id":"<run-uuid>","symbol":"BTCUSDT"}' \
  https://<host>/platform/algo/replay
```

`comparison.matched=true` means the stored decision/score is reproducible from persisted slave reports. A mismatch means policy/config changed or the stored record differs; inspect `differences` and the stored decision payload.

## Failure handling

- **Overlapping run**: `409 RUN_IN_PROGRESS` (single-flight lock). Scheduler skips the tick.
- **Too many symbols**: `400 TOO_MANY_SYMBOLS` (cap via `PLATFORM_ALGO_MAX_SYMBOLS`).
- **Missing candles**: symbol is recorded as a load error; decision path fails closed (`NO_TRADE/WAIT`, no fake neutral signal).
- **Slave panic/error/missing ticks**: slave becomes unavailable/non-voting; run continues; metric `platform_algo_slave_failures_total` increments.
- **DB persist failure**: error recorded in run result and `platform_algo_execution_failures_total`; response reports errors; risk gates still apply in-memory for the cycle.
- **Kill switch / daily loss / max positions / cooldown**: execution blocked with reason (`platform_algo_order_rejects_total`).

## Alerts (Prometheus rule names)

- `platform_algo_kill_switch` (critical, level): kill switch engaged.
- `platform_algo_daily_loss` (critical, level): daily loss breach gauge is 1.
- `platform_algo_slave_failure` (warning, event): slave unavailable/panicked.
- `platform_algo_stale_run` (warning, level): no completed run within 900s (default).
- `platform_algo_execution_failure` (critical, event): order/persistence failure.

## Deploy verification

```bash
cd /opt/quantera
git pull --ff-only origin main
# rebuild/restart service per deployment setup
curl -sS https://<host>/healthz
curl -sS https://<host>/metrics | grep platform_algo | head
```

Then run a dry-run and one persisted run with admin token, confirm `summary` and `replay` respond.

## Live mode (Phase 6 - gated, fail-closed)

Live sends are **fail-closed by default**. A real Binance spot market order is sent only when all gates pass (live enabled, bot mode live, arm active/not expired, dry-run false, confirm token configured, venue allowed, notional/orders-per-run caps satisfied) and the decision maps to a spot-safe action (no short entry). Missing/uncertain state blocks the action.

Required env (server):

```bash
PLATFORM_ALGO_LIVE_ENABLED=true              # feature flag (still fail-closed without arm)
PLATFORM_ALGO_LIVE_DRY_RUN=true              # keep true until shadow/reconciliation validated
PLATFORM_ALGO_LIVE_CONFIRM_TOKEN=<secret>    # required for /live/arm
PLATFORM_ALGO_LIVE_MAX_NOTIONAL_USD=100      # hard cap
PLATFORM_ALGO_LIVE_MAX_ORDERS_PER_RUN=2
PLATFORM_ALGO_LIVE_VENUES=BINANCE
# Binance credentials must also be configured for the trading-engine adapter (BINANCE_* env used by ExchangeCredentials::from_env).
```

Check gate status:

```bash
curl -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  "https://<host>/platform/algo/live/status?venue=binance"
```

Shadow report (recent decisions vs live gates):

```bash
curl -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  "https://<host>/platform/algo/live/shadow-report?venue=binance&limit=50"
```

Arm shadow (dry-run) live mode (no venue orders sent):

```bash
curl -X POST -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"venue":"binance","confirm_token":"<token>","dry_run":true,"max_notional_usd":100,"max_orders_per_run":2,"expires_in_sec":3600,"reason":"shadow test"}' \
  https://<host>/platform/algo/live/arm
```

Disarm:

```bash
curl -X POST -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"venue":"binance","reason":"end shadow test"}' \
  https://<host>/platform/algo/live/disarm
```

Reconcile recent live (non-shadow) orders against venue (Binance):

```bash
curl -X POST -H "Authorization: Bearer $PLATFORM_ALGO_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"venue":"binance"}' \
  https://<host>/platform/algo/live/reconcile
```

Safety notes:
- Keep `PLATFORM_ALGO_LIVE_DRY_RUN=true` until production shadow report is clean and reconciliation is understood.
- Real sends require `mode=live` bot config, active arm (`dry_run=false`), and `PLATFORM_ALGO_LIVE_DRY_RUN=false`.
- Spot-only safety: sell-as-short-entry is blocked; exits use sell on existing long position.
- Kill switch / pause / risk limits still apply; execution is idempotent by `(bot_id, symbol, action, side, bar_close_ns)`.
- Reconciliation is basic (matches by client order id via Binance open-order reports); review venue responses before increasing caps.
