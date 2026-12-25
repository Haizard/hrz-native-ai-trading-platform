# 33 — Discipline Guard

A paid add-on (`Feature::DisciplineGuard`, Core and above) that protects a trader from their own bad trading behaviour across **their own paper and live bots**. It is not a prop-firm evaluation, not FTMO rules, and not advice: it is a **hard enforcement layer** the trader opts into and configures, but cannot override while a breach is active.

## Why it exists

Bot sessions can lose money quickly through panic trading, revenge entries, overtrading, or blowing through a daily loss budget. Discipline Guard turns the trader's own stated limits into platform-enforced circuit breakers: once active, the platform refuses new bots/resumes and flattens open positions on every one of that user's bots until the next configured daily reset.

## Configuration (user-owned)

`PUT /discipline-guard` or `PUT /discipline-guard/config`:

| Field | Default | Range | Meaning |
|---|---|---|---|
| `enabled` | `false` | bool | Activates enforcement |
| `daily_max_loss_r` | `3.0` | 0.5–20 | Max realized loss in R per trading day |
| `max_trades_per_day` | `8` | 1–100 | Max closed trades per day across all bots |
| `max_consecutive_losses` | `3` | 1–20 | Consecutive losing trades that trip the guard |
| `panic_window_sec` | `600` | 60–86400 | Rolling window for panic-trade detection |
| `panic_max_trades` | `3` | 1–50 | Closed trades in the window that trip the guard |
| `cooldown_sec` | `900` | 0–86400 | Enforced cool-down lock after a breach (also carried across daily reset while active) |
| `daily_reset_utc_hour` | `0` | 0–23 | UTC hour when the trading day resets and a breach unlocks |

The user can change thresholds (including deactivating the guard) **only while not actively breached**. There is no "override breach" endpoint; a breach unlocks automatically at the next daily reset.

## Breach codes

- `DAILY_LOSS_LIMIT` — cumulative realized R ≤ `-daily_max_loss_r`
- `MAX_TRADES_PER_DAY` — closed trades ≥ `max_trades_per_day`
- `CONSECUTIVE_LOSSES` — consecutive losing trades ≥ `max_consecutive_losses`
- `PANIC_TRADING` — ≥ `panic_max_trades` closed inside `panic_window_sec`

## Enforcement points

1. `POST /bots` (create) and `POST /bots/{id}/resume` call `discipline_guard::assert_allowed`. On breach they return `403 DISCIPLINE_GUARD_BREACH` and flatten all active bots.
2. Every running bot checks the guard before and after each decision candle:
   - before: if locked, no order is placed and the kill switch is tripped;
   - after: a breach caused by the just-closed trade immediately kills every running bot of that user (live bots send the liquidation order via their kill switch) and marks remaining active bots `killed` in the database.
3. All breaches, flattens, and blocked actions are written to `discipline_guard_events`.

## API

- `GET /discipline-guard/status` — `{ entitled, config, state, events }`
- `PUT /discipline-guard/config` — upsert configuration (requires paid plan)
- `GET /discipline-guard/events?limit=50` — audit events

All routes require `Authorization: Bearer <user token>`.

## Database

Migration `0032_discipline_guard.sql`:
- `discipline_guard_configs` — one row per user
- `discipline_guard_daily_state` — one row per `(user_id, day_key)`
- `discipline_guard_events` — append-only guard audit log

Metrics use R-multiples from `trades_executed` joined to the user's `bots`, so paper and live bots are measured identically without requiring a separate account-balance ledger.
