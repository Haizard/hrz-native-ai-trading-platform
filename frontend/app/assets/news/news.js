/* News & Events blog (docs/26).
 *
 * Reads the platform's own feeds:
 *   GET /econ/next    upcoming economic releases (name, description, rule, next_ns)
 *   GET /news/latest  recent scored headlines with a short summary
 *
 * Events show a live countdown and a reminder button. Reminders are stored in
 * this browser (localStorage key `hrz.room.reminders`, shared with the Room tab
 * of the chart page) and fire 15 minutes before the release: an in-page alert
 * plus a browser notification when the browser allows notifications.
 */
(function () {
  "use strict";

  const REMINDER_KEY = "hrz.room.reminders";
  const REMIND_BEFORE_NS = 15 * 60 * 1e9;
  const $ = (id) => document.getElementById(id);

  const state = {
    events: [],
    news: [],
    tag: "all",
  };

  const TAGS = [
    ["all", "All"],
    ["btc", "Bitcoin"],
    ["eth", "Ethereum"],
    ["sol", "Solana"],
    ["xrp", "XRP"],
    ["gold", "Gold"],
    ["fed", "Fed"],
    ["dollar", "Dollar"],
    ["stocks", "Stocks"],
    ["oil", "Oil"],
  ];

  async function call(path) {
    const response = await fetch(path, { headers: { accept: "application/json" } });
    const text = await response.text();
    let body = null;
    try { body = text ? JSON.parse(text) : null; } catch (_) { body = null; }
    if (!response.ok) {
      const message =
        (body && body.error && body.error.message) ||
        (body && body.message) ||
        `Request failed (${response.status})`;
      throw new Error(message);
    }
    return body;
  }

  function sourceName(source) {
    return String(source || "news").replace(/_/g, " ");
  }

  function timeAgo(ns) {
    const ms = Number(ns) / 1e6;
    if (!Number.isFinite(ms) || ms <= 0) return "";
    const diff = Date.now() - ms;
    if (diff < 60_000) return "just now";
    if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} minutes ago`;
    if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} hours ago`;
    return new Date(ms).toLocaleDateString([], { year: "numeric", month: "short", day: "numeric" });
  }

  function fullDate(ns) {
    const ms = Number(ns) / 1e6;
    if (!Number.isFinite(ms)) return "";
    return new Date(ms).toLocaleString([], {
      weekday: "short",
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
  }

  function fmtCountdown(nsLeft) {
    if (nsLeft <= 0) return "now";
    const totalSec = Math.floor(nsLeft / 1e9);
    const d = Math.floor(totalSec / 86400);
    const h = Math.floor((totalSec % 86400) / 3600);
    const m = Math.floor((totalSec % 3600) / 60);
    const s = totalSec % 60;
    if (d > 0) return `${d}d ${h}h`;
    if (h > 0) return `${h}h ${String(m).padStart(2, "0")}m`;
    if (m > 0) return `${m}m ${String(s).padStart(2, "0")}s`;
    return `${s}s`;
  }

  function sentiment(score) {
    const value = Number(score) || 0;
    if (value > 0.2) return { label: "Bullish", tone: "up" };
    if (value < -0.2) return { label: "Bearish", tone: "down" };
    return { label: "Neutral", tone: "flat" };
  }

  function toast(text) {
    const node = $("npToast");
    node.textContent = text;
    node.hidden = false;
    clearTimeout(toast._t);
    toast._t = setTimeout(() => { node.hidden = true; }, 3200);
  }

  /* ---- Reminders --------------------------------------------------------- */

  function loadReminders() {
    try {
      const raw = JSON.parse(localStorage.getItem(REMINDER_KEY) || "[]");
      return Array.isArray(raw) ? raw : [];
    } catch (_) {
      return [];
    }
  }

  function saveReminders(list) {
    try { localStorage.setItem(REMINDER_KEY, JSON.stringify(list)); } catch (_) {}
  }

  function reminderActive(kind, next) {
    return loadReminders().some((r) => r.kind === kind && Number(r.next_ns) === Number(next));
  }

  function toggleReminder(event) {
    const kind = event.kind;
    const next = Number(event.next_ns);
    const list = loadReminders();
    const idx = list.findIndex((r) => r.kind === kind && Number(r.next_ns) === next);
    if (idx !== -1) {
      list.splice(idx, 1);
      saveReminders(list);
      toast("Reminder removed.");
    } else {
      list.push({
        kind,
        next_ns: next,
        name: event.name || String(kind || "").toUpperCase(),
        description: event.description || "",
        fired: false,
      });
      saveReminders(list);
      toast("Reminder set: 15 minutes before the release.");
      if (window.Notification && Notification.permission === "default") {
        try { Notification.requestPermission(); } catch (_) {}
      }
    }
    renderEvents();
  }

  function fireReminder(item) {
    const minutes = Math.max(0, Math.round((Number(item.next_ns) - Date.now() * 1e6) / 60e9));
    const when = minutes <= 0 ? "now" : minutes === 1 ? "in 1 minute" : `in ${minutes} minutes`;
    const text = `Reminder: ${item.name} releases ${when}.`;
    const alert = $("npReminderAlert");
    if (alert) {
      alert.textContent = text;
      alert.hidden = false;
      clearTimeout(fireReminder._t);
      fireReminder._t = setTimeout(() => { alert.hidden = true; }, 60_000);
    }
    if (window.Notification && Notification.permission === "granted") {
      try { new Notification("HRZ event reminder", { body: text }); } catch (_) {}
    }
    toast(text);
  }

  function checkReminders() {
    const list = loadReminders();
    if (!list.length) return;
    const now = Date.now() * 1e6;
    let changed = false;
    const kept = [];
    for (const item of list) {
      const next = Number(item.next_ns);
      if (!Number.isFinite(next)) continue;
      if (next < now - 3_600_000_000_000) {
        changed = true;
        continue;
      }
      if (next - now <= REMIND_BEFORE_NS && next - now > -10 * 60 * 1e9 && !item.fired) {
        item.fired = true;
        changed = true;
        fireReminder(item);
      }
      kept.push(item);
    }
    if (changed) saveReminders(kept);
  }

  /* ---- Events ------------------------------------------------------------ */

  function renderEvents() {
    const box = $("npEvents");
    box.replaceChildren();
    const now = Date.now() * 1e6;
    const upcoming = state.events
      .filter((e) => typeof e.next_ns === "number" && e.next_ns > now - 30 * 60 * 1e9)
      .sort((a, b) => a.next_ns - b.next_ns);

    if (!upcoming.length) {
      const empty = document.createElement("p");
      empty.className = "npEmpty";
      empty.textContent = "No upcoming events are scheduled right now.";
      box.append(empty);
      return;
    }

    for (const event of upcoming) {
      const card = document.createElement("article");
      card.className = "npEvent";

      const head = document.createElement("div");
      head.className = "npEventHead";
      const kind = document.createElement("span");
      kind.className = "npEventKind";
      kind.textContent = String(event.kind || "").toUpperCase();
      const countdown = document.createElement("span");
      countdown.className = "npEventCountdown";
      countdown.dataset.next = String(event.next_ns);
      countdown.textContent = `in ${fmtCountdown(event.next_ns - now)}`;
      head.append(kind, countdown);

      const name = document.createElement("h3");
      name.className = "npEventName";
      name.textContent = event.name || String(event.kind || "").toUpperCase();

      const description = document.createElement("p");
      description.className = "npEventDesc";
      description.textContent = event.description || "";

      const foot = document.createElement("div");
      foot.className = "npEventFoot";
      const when = document.createElement("span");
      when.className = "npEventWhen";
      when.textContent = fullDate(event.next_ns);
      const rule = document.createElement("span");
      rule.className = "npEventRule";
      rule.textContent = event.rule || "";
      const remind = document.createElement("button");
      remind.type = "button";
      remind.className = "npRemind";
      const on = reminderActive(event.kind, event.next_ns);
      remind.classList.toggle("on", on);
      remind.textContent = on ? "Reminder on" : "Remind me";
      remind.title = on
        ? "Reminder set for 15 minutes before this release"
        : "Remind me 15 minutes before this release";
      remind.addEventListener("click", () => toggleReminder(event));
      foot.append(when, rule, remind);

      card.append(head, name, description, foot);
      box.append(card);
    }
  }

  function paintCountdowns() {
    const now = Date.now() * 1e6;
    for (const node of document.querySelectorAll(".npEventCountdown")) {
      const next = Number(node.dataset.next);
      if (!Number.isFinite(next)) continue;
      const left = next - now;
      node.textContent = left <= 0 ? "released" : `in ${fmtCountdown(left)}`;
    }
  }

  async function loadEvents() {
    try {
      const sched = await call("/econ/next");
      state.events = Array.isArray(sched && sched.releases) ? sched.releases : [];
    } catch (_) {
      state.events = [];
    }
    renderEvents();
  }

  /* ---- News feed --------------------------------------------------------- */

  function renderFilters() {
    const box = $("npFilters");
    box.replaceChildren();
    for (const [tag, label] of TAGS) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "npFilter";
      button.dataset.tag = tag;
      button.textContent = label;
      button.setAttribute("aria-pressed", String(tag === state.tag));
      button.addEventListener("click", () => {
        state.tag = tag;
        renderFilters();
        renderNews();
      });
      box.append(button);
    }
  }

  function renderNews() {
    const box = $("npFeed");
    box.replaceChildren();
    const items = state.tag === "all"
      ? state.news
      : state.news.filter((item) => Array.isArray(item.tags) && item.tags.includes(state.tag));

    if (!items.length) {
      const empty = document.createElement("p");
      empty.className = "npEmpty";
      empty.textContent = state.news.length
        ? "No recent headlines match this topic."
        : "No news is available right now. The feed refreshes every few minutes.";
      box.append(empty);
      return;
    }

    for (const item of items) {
      const card = document.createElement("article");
      card.className = "npCard";

      const meta = document.createElement("div");
      meta.className = "npCardMeta";
      const source = document.createElement("span");
      source.className = "npSource";
      source.textContent = sourceName(item.source);
      const ago = document.createElement("span");
      ago.textContent = timeAgo(item.published_ns);
      const tone = sentiment(item.score);
      const chip = document.createElement("span");
      chip.className = `npTone npTone--${tone.tone}`;
      chip.textContent = tone.label;
      chip.title = "Headline sentiment from the platform's word list. Context, not a signal.";
      meta.append(source, ago, chip);

      const title = document.createElement("h3");
      title.className = "npCardTitle";
      if (item.url) {
        const link = document.createElement("a");
        link.href = item.url;
        link.target = "_blank";
        link.rel = "noopener noreferrer";
        link.textContent = item.title || "";
        title.append(link);
      } else {
        title.textContent = item.title || "";
      }

      const summary = document.createElement("p");
      summary.className = "npCardSummary";
      summary.textContent = item.summary || item.title || "";

      card.append(meta, title, summary);

      if (Array.isArray(item.tags) && item.tags.length) {
        const tags = document.createElement("div");
        tags.className = "npTags";
        for (const tag of item.tags) {
          const badge = document.createElement("span");
          badge.className = "npTag";
          badge.textContent = tag;
          tags.append(badge);
        }
        card.append(tags);
      }
      box.append(card);
    }
  }

  async function loadNews() {
    try {
      const latest = await call("/news/latest?limit=50");
      state.news = latest && Array.isArray(latest.items) ? latest.items : [];
    } catch (_) {
      state.news = [];
    }
    renderNews();
    $("npUpdated").textContent = `Updated ${new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`;
  }

  function init() {
    renderFilters();
    loadEvents();
    loadNews();
    checkReminders();
    setInterval(paintCountdowns, 15_000);
    setInterval(checkReminders, 15_000);
    setInterval(loadEvents, 5 * 60_000);
    setInterval(loadNews, 5 * 60_000);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
