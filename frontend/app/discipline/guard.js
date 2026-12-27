/* Discipline Guard dashboard: user-configurable, hard-enforced daily limits. */
(function () {
  "use strict";
  const $ = (id) => document.getElementById(id);
  const TOKEN_KEY = "atp.token";
  const token = () => localStorage.getItem(TOKEN_KEY) || "";
  let entitled = false;

  async function call(path, options = {}) {
    const headers = Object.assign({ "content-type": "application/json" }, options.headers || {});
    if (token()) headers.authorization = "Bearer " + token();
    const response = await fetch(path, Object.assign({}, options, { headers }));
    const text = await response.text();
    let body = null;
    try { body = text ? JSON.parse(text) : null; } catch (_) { body = null; }
    if (!response.ok) {
      const message = (body && body.error && body.error.message) || `Request failed (${response.status})`;
      const err = new Error(message);
      err.status = response.status;
      err.code = body && body.error && body.error.code;
      throw err;
    }
    return body;
  }

  function setBadge(text, cls) {
    const b = $("dgBadge");
    b.textContent = text;
    b.className = "dg-badge" + (cls ? " " + cls : "");
  }

  function renderState(data) {
    const cfg = data.config;
    const state = data.state;
    $("dgEnabled").checked = Boolean(cfg && cfg.enabled);
    if (cfg) {
      $("dgMaxLoss").value = cfg.daily_max_loss_r;
      $("dgMaxTrades").value = cfg.max_trades_per_day;
      $("dgConsecLoss").value = cfg.max_consecutive_losses;
      $("dgPanicWin").value = cfg.panic_window_sec;
      $("dgPanicMax").value = cfg.panic_max_trades;
      $("dgCooldown").value = cfg.cooldown_sec;
      $("dgResetHour").value = cfg.daily_reset_utc_hour;
      $("dgResetNote").textContent = `Daily reset at ${String(cfg.daily_reset_utc_hour).padStart(2, "0")}:00 UTC. Breaches unlock automatically at the next reset; there is no manual override.`;
    }
    setBadge(
      !entitled ? "Paid plan required" : cfg && cfg.enabled ? (state && state.breached ? "LOCKED" : "GUARD ACTIVE") : "Guard off",
      !entitled ? "off" : cfg && cfg.enabled ? (state && state.breached ? "off" : "on") : ""
    );
    $("dgUpgrade").hidden = entitled;
    $("dgGrid").hidden = !entitled;
    $("dgDay").textContent = state ? state.day_key : "";
    $("dgRealized").textContent = state ? `${Number(state.realized_r).toFixed(2)}R` : "0.00R";
    $("dgRealized").className = state && state.realized_r <= -(cfg ? cfg.daily_max_loss_r : 3) ? "bad" : "good";
    $("dgTrades").textContent = state ? String(state.trade_count) : "0";
    $("dgConsec").textContent = state ? String(state.consecutive_losses) : "0";
    $("dgLocked").textContent = state && state.breached ? "YES" : "NO";
    $("dgLocked").className = state && state.breached ? "bad" : "good";
    if (state && state.breach_reason) {
      $("dgReason").textContent = state.breach_reason;
      $("dgReason").hidden = false;
    } else {
      $("dgReason").hidden = true;
    }
    const events = Array.isArray(data.events) ? data.events : [];
    const box = $("dgEvents");
    box.replaceChildren();
    if (!events.length) {
      const p = document.createElement("div");
      p.className = "dg-eventsEmpty";
      p.textContent = "No guard events yet.";
      box.append(p);
      return;
    }
    const table = document.createElement("table");
    table.className = "dg-table";
    table.innerHTML = "<thead><tr><th>Time</th><th>Event</th><th>Detail</th></tr></thead><tbody></tbody>";
    const tbody = table.querySelector("tbody");
    for (const ev of events) {
      const tr = document.createElement("tr");
      const kind = ev.event_type || ev.breach_code || "event";
      tr.innerHTML = `<td class="t"></td><td><span class="dg-pill"></span></td><td class="m"></td>`;
      tr.querySelector(".t").textContent = (ev.created_at || "").replace("T", " ").slice(0, 19) + "Z";
      const pill = tr.querySelector(".dg-pill");
      pill.textContent = kind;
      pill.classList.add(kind);
      tr.querySelector(".m").textContent = ev.reason || "";
      tbody.append(tr);
    }
    box.append(table);
  }

  async function refresh() {
    if (!token()) {
      setBadge("Sign in required", "off");
      $("dgUpgrade").hidden = false;
      return;
    }
    try {
      const data = await call("/discipline-guard/status");
      entitled = Boolean(data.entitled);
      renderState(data);
    } catch (err) {
      if (err.status === 401) {
        setBadge("Sign in required", "off");
        $("dgUpgrade").hidden = true;
        $("dgGrid").hidden = true;
      } else if (err.status === 402) {
        entitled = false;
        setBadge("Paid plan required", "off");
        $("dgUpgrade").hidden = false;
        $("dgGrid").hidden = true;
      } else {
        setBadge("Unavailable", "off");
      }
      if (err.status !== 402) {
        $("dgError").textContent = err.message;
        $("dgError").hidden = false;
      }
    }
  }

  $("dgForm").addEventListener("submit", async (event) => {
    event.preventDefault();
    $("dgError").hidden = true;
    $("dgSave").disabled = true;
    try {
      await call("/discipline-guard/config", {
        method: "PUT",
        body: JSON.stringify({
          enabled: $("dgEnabled").checked,
          daily_max_loss_r: Number($("dgMaxLoss").value),
          max_trades_per_day: Number($("dgMaxTrades").value),
          max_consecutive_losses: Number($("dgConsecLoss").value),
          panic_window_sec: Number($("dgPanicWin").value),
          panic_max_trades: Number($("dgPanicMax").value),
          cooldown_sec: Number($("dgCooldown").value),
          daily_reset_utc_hour: Number($("dgResetHour").value),
        }),
      });
      await refresh();
    } catch (err) {
      $("dgError").textContent = err.message;
      $("dgError").hidden = false;
    } finally {
      $("dgSave").disabled = false;
    }
  });

  $("dgRefresh").addEventListener("click", refresh);
  refresh();
})();
