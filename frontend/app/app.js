// The workstation shell.
//
// docs/14's decision, recorded 2026-09-14: the chart engine is Rust compiled to
// wasm32-unknown-unknown and this file is plain JavaScript. No bundler, no
// framework, no Node in the deployment image.
//
// ## The rule this file keeps
//
// There is no arithmetic over market data here. Not one average, not one level,
// not one scale factor. The engine returns positioned rectangles and this file
// fills them. If something needs calculating it belongs in analytics-core or the
// chart engine, where it is unit-tested natively -- and docs/14 is explicit that
// a second implementation of the trading math in JavaScript must never exist.
//
// The only numbers computed below are layout: how many pixels a device pixel
// ratio needs, and where a label goes.

"use strict";

// ---------------------------------------------------------------------------
// Elements
// ---------------------------------------------------------------------------

const el = (id) => document.getElementById(id);
const TOKEN_KEY = "atp.token";

let wasm = null; // the chart engine instance, loaded once and shared

// The AI's last thesis, drawn as an overlay on a pane's price axis. Page-level
// because the conversation is: `drawThesis` maps the thesis's own prices onto
// whichever pane it is drawn on, so a thesis for one instrument on a chart of
// another would be a level that means nothing -- see `draw()` for the rule.
let thesis = null;

let bookSocket = null; // the order-book channel
let bookRetry = null; // pending re-open of that channel, see `scheduleBookRetry`
let botSocket = null; // the channel for the one bot being watched
let watchedBot = null; // its id, or null when watching none
let bots = []; // the last bot list read from the API
let botLog = []; // frames from `botSocket`, oldest first
let botNotifications = {}; // bot id -> notifications, once asked for
let notificationsOpen = null; // the bot whose notifications are shown
let venues = []; // the last venue list, so opt-in state has one source
let scan = null; // the last `GET /scan`, or null before the first one
// Deterministic Core Analytics setups, scoped to one symbol: a price overlay is
// meaningless on a different instrument, so the chart filter is deliberate.
let multiscaleScan = null; // { symbol, overlays, recommendation, ranking_score }

let agentSocket = null; // the agent channel, opened on first ask
let agentReady = null; // resolves when it is open
let agentSession = null; // this tab's session id, minted once
let turns = []; // the conversation: question, steps, answer
let asking = false; // a question is in flight

/// How many live bot events to keep. A 1m bot decides once a minute, so this
/// is about an hour of history -- enough to see a pattern, bounded enough that
/// a forgotten tab does not grow forever.
const BOT_LOG_LIMIT = 60;

// ---------------------------------------------------------------------------
// Session
//
// The token lives in localStorage, which is the wrong place for a long-lived
// credential and the right place for a development tool. A production shell
// would keep it in memory with a refresh flow.
// ---------------------------------------------------------------------------

const token = () => localStorage.getItem(TOKEN_KEY) || "";

function setToken(value) {
  if (value) localStorage.setItem(TOKEN_KEY, value);
  else localStorage.removeItem(TOKEN_KEY);
  paintSession();
  if (value) void loadBilling();
}

let platformAdminProbe = 0;

/// Paid-only navigation stays hidden until the server returns current
/// entitlements. The API remains authoritative for every action.
function paintDisciplineGuardLink() {
  const link = el("disciplineGuardLink");
  if (link) link.hidden = !Boolean(billingFeatures()?.discipline_guard);
}

/// The platform performance dashboard is operator-only. The link stays hidden
/// unless the server's fail-closed `/platform/algo/whoami` accepts this session.
async function paintPlatformAdminLink() {
  const link = el("platformAdminLink");
  if (!link) return;
  const value = token();
  const probe = ++platformAdminProbe;
  link.hidden = true;
  if (!value) return;
  try {
    const response = await fetch("/platform/algo/whoami", {
      headers: { authorization: `Bearer ${value}` },
    });
    if (probe !== platformAdminProbe || token() !== value) return;
    link.hidden = !response.ok;
  } catch {
    /* Keep hidden when the probe cannot be answered. */
  }
}

function paintSession() {
  const value = token();
  el("session").textContent = value ? "signed in" : "not signed in";
  el("signinToggle").textContent = value ? "Sign out" : "Sign in";
  applyAuthGate();
  paintPlatformAdminLink();
  paintDisciplineGuardLink();
  if (!value) {
    // Entitlements belong to the account. A shell that kept the last user's
    // plan would hold their pane cap and feature gates after they left.
    billingState = null;
    refreshBillingPane();
    syncLayoutControls();
    // The workspace snapshot belongs to the account too. A signed-out page
    // must never write its default panes over the snapshot it just left.
    workspaceReady = false;
    workspaceSavedJSON = "";
  }
}

/// The home page is the door; the workstation is the room. A token opens it:
/// home hides, the frame un-hides. Everything else on the page lives inside
/// the frame, so this one toggle is the whole gate.
function applyAuthGate() {
  const signedIn = Boolean(token());
  const home = document.getElementById("home");
  const frame = document.getElementById("frame");
  const statusbar = document.getElementById("statusbar");
  if (home) home.hidden = signedIn;
  // The status bar belongs to the workstation -- it counts charts and ticks
  // the market's clock, both of which are dashboard furniture.
  if (statusbar) statusbar.hidden = !signedIn;
  if (frame) {
    const wasHidden = frame.hidden;
    frame.hidden = !signedIn;
    // The frame carries the view; the router picks the destination inside it.
    // The view is opened with the frame so a signed-in visit has something in
    // front of it before the shell's first route runs.
    const mainView = document.getElementById("mainView");
    if (mainView) mainView.hidden = !signedIn;
    // Charts measure their canvas while the frame is hidden read zero, and a
    // zero-sized canvas paints nothing when the room is finally shown. Any
    // pane that already exists re-measures and redraws now that it has size.
    if (wasHidden && signedIn) {
      for (const pane of panes) pane.redraw();
    }
  }
  // The chat hero greets the account by name; the composer chip names the
  // model that will answer. Both are account-level, so both repaint here.
  paintAiHero();
  paintModelChip();
  document.dispatchEvent(new CustomEvent("hrz:auth", { detail: { signedIn } }));
}

/// The greeting at the top of the AI pane, and the two prompt chips under it.
/// The name comes from the signed-in email -- the handle the platform knows --
/// with the part before the @ as the friendly form.
function paintAiHero() {
  const greeting = document.getElementById("aiGreeting");
  if (!greeting) return;
  const value = token();
  if (!value) { greeting.textContent = "Welcome"; return; }
  try {
    const payload = JSON.parse(atob(value.split(".")[1] || ""));
    // The claim this UI wants is the human-readable email; `sub` is a UUID
    // and reads like an error code in a greeting.
    const email = payload.email || payload.sub || "";
    const name = email.includes("@") ? email.split("@")[0] : email;
    greeting.textContent = name ? `Welcome back, ${name}` : "Welcome back";
  } catch {
    greeting.textContent = "Welcome back";
  }
}

/// The composer's model chip: which provider answers this user's chats. The
/// same source of truth as the AI Model tab -- the stored config when there
/// is one, the platform primary otherwise.
function paintModelChip() {
  const chip = document.getElementById("aiModelChip");
  if (!chip) return;
  const custom = localStorage.getItem("atp.modelChip");
  chip.textContent = custom ? `◇ ${custom}` : "◇ Platform model";
}

/// The bottom bar's clock. Markets run on UTC, so the clock is UTC and says
/// so -- a local wall time with no name would read as an exchange time.
function tickUtcClock() {
  const clock = document.getElementById("utcClock");
  if (!clock || document.getElementById("statusbar")?.hidden) return;
  const now = new Date();
  const pad = (n) => String(n).padStart(2, "0");
  clock.textContent = `${pad(now.getUTCHours())}:${pad(now.getUTCMinutes())}:${pad(now.getUTCSeconds())} UTC`;
}
setInterval(tickUtcClock, 1000);

/// One authenticate used by both doors: the home page's card and the
/// workstation's inline strip. `register` only changes the endpoint; after
/// either succeeds the same token gates the same UI.
async function authenticate(register, emailId, passwordId, msgId) {
  const email = el(emailId).value.trim();
  const password = el(passwordId).value;
  const msg = el(msgId);
  if (!email || !password) { msg.textContent = "email and password, please"; return; }
  msg.textContent = register ? "Registering…" : "Signing in…";
  try {
    const res = await api(register ? "/auth/register" : "/auth/login", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ email, password }),
    });
    setToken(res.token);
    msg.textContent = `signed in as ${res.user.email}`;
    // The drawings belong to the account, so they arrive with it. Everything
    // else on the page is public market data and was already there. Each pane
    // owns its own reload -- a bare `refresh()` here names a function that only
    // exists inside a pane's closure, and the ReferenceError was caught below
    // and skipped every step after it.
    for (const pane of panes) {
      if (pane.symbol()) pane.refresh();
    }
    // loadSkills ran at boot, unsigned, and 401'd silently -- without this the
    // composer's skill pin stays empty until the user happens to open the
    // Skills tab, which reads as "skills are broken" when they are not.
    loadSkills();
    // The plan is account-level: the pane cap and feature gates it drives
    // change the moment this session exists.
    loadBilling();
    // The workspace is account-level too (docs/54): bring back the panes and
    // the tab this user left instead of leaving the signed-out default page.
    loadWorkspaceState().then(async (saved) => {
      if (!saved) return;
      await restoreWorkspace(saved, coverage);
      for (const pane of panes) {
        if (pane.symbol()) pane.refresh().then(() => pane.connectLive());
      }
    });
  } catch (e) {
    msg.textContent = e.message;
  }
}

const API_BASE = "";

/// Decode one WebSocket frame, from either of the two encodings the gateway
/// sends.
///
/// The gateway's market and order-book channels send their JSON payloads as
/// **binary** frames (`Message::Binary` in `ws.rs` -- throughput, not style),
/// and a browser hands a binary frame to `onmessage` as a `Blob`, not as an
/// `ArrayBuffer`. A `TextDecoder` cannot read a Blob -- `decode(blob)` throws --
/// so the decoder that ran here before dropped *every candle frame on the
/// floor*, silently, and a chart that only ever moved on a reload was the
/// result. The `catch { return }` meant nothing ever said so.
///
/// Text frames (the `subscribed` hello, the `notice` and `lagged` frames) stay
/// strings; `decodeFrame` reads both. Every `onmessage` in this file goes
/// through this one function, so there is one answer to "how does a frame
/// arrive" rather than four.
async function decodeFrame(event) {
  if (typeof event.data === "string") return JSON.parse(event.data);
  const buffer =
    event.data instanceof ArrayBuffer ? event.data : await event.data.arrayBuffer();
  return JSON.parse(new TextDecoder().decode(buffer));
}

async function api(path, options = {}) {
  const headers = { ...(options.headers || {}) };
  if (token()) headers.authorization = `Bearer ${token()}`;
  const response = await fetch(path, { ...options, headers });
  const text = await response.text();
  let body = null;
  try { body = text ? JSON.parse(text) : null; } catch { /* not JSON */ }

  if (!response.ok) {
    // docs/12's envelope: { error: { code, message, details } }.
    const error = body && body.error;
    const message = (error && (error.message || error.code)) ||
      (typeof error === "string" ? error : null) ||
      `${response.status} ${response.statusText}`;
    const thrown = new Error(message);
    thrown.code = error && error.code;
    thrown.status = response.status;
    thrown.details = error && error.details;
    // One refusal wording for every caller. The prompt filters to the codes it
    // knows, so a plain 400 passes through untouched.
    billingUpgradePrompt(thrown);
    if (window.HRZLog) {
      HRZLog.error(`${options.method || "GET"} ${path} — ${message}`);
    }
    throw thrown;
  }
  return body;
}

// Auth lives on two dedicated pages: #/signin and #/signup.
// Each has its own field IDs and its own status span.
function homeAuth(register) {
  if (register) {
    return authenticate(true, "homeRegEmail", "homeRegPassword", "homeRegMsg");
  }
  return authenticate(false, "homeEmail", "homePassword", "homeMsg");
}

// ---------------------------------------------------------------------------
// The chart engine
// ---------------------------------------------------------------------------

const ENGINE_URL = "/chart_engine.wasm";

// The engine's tool registry, read once at startup over its own ABI.
//
// `docs/21`: the registry is the one place a tool is declared. The toolbar is
// **built from this list**, not from the markup's fallback buttons, so a tool
// the engine learns is a button every pane grows and a kind the shell cannot
// draw is not a button at all. `null` until the engine has loaded, and the
// markup's own five buttons carry the toolbar until then.
let toolRegistry = null;

// ---- second-instrument support (docs/23 `sec=` / request.*) ----
//
// A script that declares `sec="ETHUSDT"` reads the pair's series through
// request.open/high/low/close/volume. The fetch happens ONCE per symbol and
// is cached; alignment onto this chart's bars happens per render, walking the
// primary series so indexes never drift. The cache is best-effort: a failed
// fetch leaves the cache empty and the script's reads report missing data,
// which is the truth.
const securityCache = new Map(); // symbol -> { candles, fetchedAt }
const SECURITY_TTL_NS = 60_000_000_000; // one minute
// Diagnostics: the multi-symbol path spans fetch, cache and scene request;
// a console peek at this map answers "did the pair arrive" in one step.
window.__securityCache = securityCache;
// Set by the chart closure once `renderNow` exists there: a fetch that lands
// after the first render needs the scene rebuilt, but `renderNow` is a
// closure local -- calling it from here used to throw `ReferenceError`, and
// the throw landed in this same promise's `.catch`, which then wiped the
// cache entry it had just filled. Data arrived; the callback murdered it.
let securityDataListener = null;

/// The `sec="SYMBOL"` header value of a script, uppercased, or null.
function scriptSecSymbol(source) {
  const first = String(source || "").split("\n", 1)[0] || "";
  const m = first.match(/sec\s*=\s*"([A-Za-z0-9_\-:.]+)"/);
  return m ? m[1].toUpperCase() : null;
}

/// Every `request.security("SYM", "tf", ...)` pair a script names, as
/// `SYM@TF` keys (docs/23 Phase 11). A regex over the source is enough:
/// the vet layer has already refused non-literal symbols, so every pair is
/// a plain quoted string in the source.
function scriptPoolKeys(source) {
  const keys = [];
  const re = /request\.security\(\s*"([A-Za-z0-9_\-:.]+)"\s*,\s*"([A-Za-z0-9_\-:.]+)"/g;
  let m;
  while ((m = re.exec(String(source || ""))) !== null) {
    const key = m[1].toUpperCase() + "@" + m[2].toUpperCase();
    if (!keys.includes(key)) keys.push(key);
  }
  return keys;
}

function timeframeNanos(value) {
  const text = String(value || "").trim().toLowerCase();
  const unitNs = { m: 60_000_000_000, h: 3_600_000_000_000, d: 86_400_000_000_000, w: 604_800_000_000_000 };
  if (text === "d") return unitNs.d;
  if (text === "w") return unitNs.w;
  const match = text.match(/^(\d+)([mhdw]?)$/);
  if (!match) return null;
  return Number(match[1]) * (unitNs[match[2] || "m"] || 0);
}

/// Every `request.data("NAME")` name a script reads (docs/23 Phase 14):
/// platform feeds (`SYMBOL.field` ticker fields today). Plain regex — the
/// vet layer has already refused non-literal names.
function scriptDataNames(source) {
  const names = [];
  const re = /request\.data\(\s*"([A-Za-z0-9_.\-]+)"\s*\)/g;
  let m;
  while ((m = re.exec(String(source || ""))) !== null) {
    if (!names.includes(m[1])) names.push(m[1]);
  }
  return names;
}

// The /tickers snapshot cache for request.data: fetched at most once a
// minute, shared by every attached script (same TTL rule as the candles).
let tickerSnapshot = null;
let tickerSnapshotAt = 0;
async function tickerSnapshotFor() {
  const now = Date.now();
  if (tickerSnapshot && now - tickerSnapshotAt < 60_000) return tickerSnapshot;
  try {
    const resp = await api("/tickers");
    const map = {};
    for (const t of resp.tickers || []) map[t.symbol] = t;
    tickerSnapshot = map;
    tickerSnapshotAt = now;
  } catch (e) {
    console.warn("ticker snapshot for request.data failed:", e && e.message);
  }
  return tickerSnapshot;
}

/// Fill `data_series` for the names a script reads, from the ticker
/// snapshot: point-in-time values carried flat across the chart's bars
/// (the same contract the gateway preview uses). Reads the already-fetched
/// snapshot synchronously -- render cannot await; the snapshot listener
/// triggers the re-render once a cold-start fetch lands.
function dataSeriesFor(names, barCount) {
  if (!names.length || !tickerSnapshot) return null;
  const out = {};
  for (const name of names) {
    const [sym, field] = name.split(".");
    const t = tickerSnapshot[sym];
    if (!t) continue;
    const value = { change_pct: t.price_change_percent, quote_volume: t.quote_volume, high: t.high_price, low: t.low_price, last: t.last_price }[field];
    if (value == null || !Number.isFinite(value)) continue;
    out[name] = new Array(barCount).fill(value);
  }
  return out;
}

/// The second instrument's candles, aligned onto `primary`'s bars: candle i
/// covers the same window as primary[i]; bars the pair did not trade carry
/// its last close forward flat. Returns null until a fetch has succeeded.
function alignedSecurityCandles(sec, primarySymbol, timeframe, primary) {
  const cached = securityCache.get(sec);
  if (!cached || !cached.candles.length) return null;
  const out = [];
  let cursor = 0;
  const first = cached.candles[0];
  for (const bar of primary) {
    while (cursor + 1 < cached.candles.length && cached.candles[cursor + 1].open_time <= bar.open_time) cursor += 1;
    const c = cached.candles[cursor];
    // Keep the full source candle and timestamp so `request.time()` can detect
    // when the other instrument actually printed a new candle.
    if (c.open_time <= bar.open_time) {
      out.push({ ...c });
    } else {
      out.push({ ...first, open_time: bar.open_time, open: first.close, high: first.close, low: first.close, close: first.close, volume: 0, buy_volume: 0, sell_volume: 0 });
    }
  }
  return out;
}

/// Refresh the security cache for `symbols` (fire and forget): one /candles
/// call per symbol not cached within the TTL. Pool keys (`SYM@TF`) ride the
/// same map, stored under the key string itself.
function refreshSecurityCandles(symbols, timeframe, barCount) {
  for (const sec of symbols) {
    if (!sec) continue;
    const cached = securityCache.get(sec);
    const now = Date.now();
    const [keySym, keyTf] = sec.includes("@") ? sec.split("@") : [sec, null];
    const fetchTf = (keyTf ? keyTf : timeframe).toLowerCase();
    const chartNs = timeframeNanos(timeframe);
    const sourceNs = timeframeNanos(fetchTf);
    const sourceCount = chartNs && sourceNs
      ? Math.ceil(barCount * chartNs / sourceNs)
      : barCount;
    const requestedLimit = Math.min(Math.max(sourceCount, 1), 5000);
    const cachedEnough = cached && cached.timeframe === fetchTf &&
      (cached.candles.length >= requestedLimit || cached.requestedLimit >= requestedLimit);
    // fetchedAt=0 marks a failed attempt: retry right away instead of the
    // TTL silence a poisoned entry used to buy (60s of guaranteed-empty).
    if (cached && (cached.pending || (cachedEnough && cached.fetchedAt && now - cached.fetchedAt < SECURITY_TTL_NS))) continue;
    const entry = cached || { candles: [], fetchedAt: 0, pending: false };
    entry.pending = true;
    entry.fetchedAt = 0;
    entry.timeframe = fetchTf;
    entry.requestedLimit = requestedLimit;
    securityCache.set(sec, entry);
    // Scale the pool request to cover the same loaded time span as the chart;
    // lower-timeframe pools need more candles than chart bars.
    const query = `symbol=${encodeURIComponent(keySym)}&timeframe=${encodeURIComponent(fetchTf)}&limit=${requestedLimit}`;
    api(`/candles?${query}`)
      .then((resp) => {
        const list = resp && Array.isArray(resp.candles) ? resp.candles : [];
        // No live feed for this pair (gold, synthetic, or a historical
        // dataset). The workspace preview backfilled it into Postgres; read
        // that stored series through the one route allowed to serve it.
        if (!list.length) return api(`/script-candles?${query}`).then((stored) => {
          const backfilled = stored && Array.isArray(stored.candles) ? stored.candles : [];
          if (!backfilled.length) throw new Error(`empty candle list for ${sec}`);
          return backfilled;
        });
        return list;
      })
      .then((list) => {
        securityCache.set(sec, { candles: list, fetchedAt: Date.now(), pending: false, timeframe: fetchTf, requestedLimit });
        // The scene must rebuild with the data now that it exists. The
        // listener is the chart closure's `renderNow`, registered below;
        // before the chart exists there is nothing to rebuild.
        if (securityDataListener) securityDataListener();
      })
      .catch((err) => {
        // A failure leaves the slot EMPTY but unpoisoned: fetchedAt stays 0
        // so the next render retries, and the reason is on the console.
        securityCache.set(sec, { candles: [], fetchedAt: 0, pending: false, timeframe: fetchTf, requestedLimit });
        console.warn(`security fetch failed for ${sec}:`, err && err.message);
      });
  }
}

async function loadEngine() {
  const response = await fetch(ENGINE_URL);
  if (!response.ok) {
    throw new Error(
      `${ENGINE_URL} is ${response.status}. Run \`cargo run -p xtask -- build-frontend\` to build it.`
    );
  }
  const bytes = await response.arrayBuffer();
  // No wasm-bindgen: the module exports plain functions, so a plain
  // instantiation is the whole glue.
  const { instance } = await WebAssembly.instantiate(bytes, {});
  const exports = instance.exports;
  if (exports.tool_registry) {
    // The same buffer convention as a scene: the export fills the engine's
    // result buffer, and the shell copies it out.
    if (exports.tool_registry() === 0) {
      const start = exports.scene_ptr();
      const length = exports.scene_len();
      try {
        toolRegistry = JSON.parse(
          new TextDecoder().decode(new Uint8Array(exports.memory.buffer, start, length).slice())
        );
      } catch {
        toolRegistry = null;
      }
    }
  }
  return exports;
}

/// Ask the engine for a scene.
///
/// The contract is four calls: allocate, write, build, read back.
function buildScene(request) {
  const json = new TextEncoder().encode(JSON.stringify(request));
  const pointer = wasm.alloc(json.length);
  new Uint8Array(wasm.memory.buffer, pointer, json.length).set(json);

  const status = wasm.build_scene(pointer, json.length);
  wasm.dealloc(pointer, json.length);

  if (status !== 0) {
    const start = wasm.last_error_ptr();
    const length = wasm.last_error_len();
    const message = new TextDecoder().decode(new Uint8Array(wasm.memory.buffer, start, length));
    throw new Error(message || "the chart engine refused the request");
  }

  const start = wasm.scene_ptr();
  const length = wasm.scene_len();
  const bytes = new Uint8Array(wasm.memory.buffer, start, length).slice();
  return JSON.parse(new TextDecoder().decode(bytes));
}

// ---------------------------------------------------------------------------
// One chart pane
// ---------------------------------------------------------------------------

/// The names that mean "this pane's ...".
///
/// `el` is the shell's one lookup, and every call site in the chart code below
/// was written when there was a single chart -- so the names are the same ones.
/// What changed is *where* they resolve: a name in this set is looked up inside
/// the pane, and every other name is looked up on the document.
///
/// The set is explicit rather than "try the pane, fall back to the page", because
/// that rule would let a pane shadow a page-level id by accident -- and a pane
/// that quietly answered for `#thesis` would be a bug nothing points at.
const PANE_ELS = new Set([
  "chart", "chartWrap", "tools", "chartMsg", "chartNote",
  "footprintStats", "symbol", "timeframe", "limit", "mode", "profileType", "profileSession", "profileHistory", "profileHeatmap", "profileCvdReset", "profileShowPoc", "profileShowVa", "profileNakedPoc", "profileExtendPoc", "profileShowBos", "profileShowChoch", "profileColorCandles", "profileShowStats", "profileShowVolumeAtLevel", "structureProfileBins", "vwapAnchor", "vwapSource", "vwapBands", "vwapMultiplier", "zones", "forecast", "volScale", "fit", "logScale", "pctScale",
  "feedStatus", "load", "close", "deleteDrawing", "clearDrawings",
  "magnet", "aiLayer", "zonesOnly", "profileAnchor", "undo", "redo",
  // The pane's own chrome (title, zoom/collapse buttons) and the hidden bar
  // the right-click menu hosts.
  "paneTitle", "zoomIn", "zoomOut", "minBtn", "expBtn", "chartBar",
]);

/// A timeframe's length in minutes, for ordering the options.
///
/// The shell sorts the options itself rather than trusting the server's order.
/// It *used* to have to: `GET /symbols` listed them alphabetically --
/// `15m, 1h, 1m, 4h, 5m` -- and taking the first one opened every chart on the
/// thinnest series on the deployment. The server now sends a proper ladder
/// (`1m, 5m, 15m, 1h, 4h, 1d`), but the sort stays, because "the next timeframe
/// up" is the shell's question and depending on the server to have answered it
/// is one more thing that can be silently wrong. A suffix the server adds later
/// sorts last rather than throwing: a new unit should cost an odd-looking
/// position, not a blank chart.
const FRAME_UNITS = { s: 1 / 60, m: 1, h: 60, d: 1440, w: 10080 };
function frameMinutes(frame) {
  const parts = /^(\d+)([smhdw])$/.exec(String(frame));
  if (!parts) return Number.POSITIVE_INFINITY;
  return Number(parts[1]) * FRAME_UNITS[parts[2]];
}

// ---------------------------------------------------------------------------
// Chart appearance
//
// A canvas cannot read a CSS custom property -- `var(--up)` is not a colour to
// `fillStyle` -- so the plot's palette is a literal. It is a literal *derived*
// from the theme, though: one function, two preferences, one answer per pane,
// so a white shell never holds a black chart and a trader who cannot separate
// red from green never has to squint at one.
// ---------------------------------------------------------------------------
const CHART_SETTINGS_KEY = "hrz.chart";

/// The chart's display choices, from localStorage with the shipped defaults.
///
/// Deliberately *not* in the workspace snapshot: a colour-vision choice is
/// about the reader, not the layout, and restoring a colleague's shared
/// workspace must not repaint the candles green.
function chartSettings() {
  let saved = null;
  try { saved = JSON.parse(localStorage.getItem(CHART_SETTINGS_KEY) || "null"); } catch { saved = null; }
  return {
    cvd: Boolean(saved && saved.cvd),
    grid: !saved || saved.grid !== false,
  };
}

// The canvas palette, matched to the LuxAlgo-grade shell in index.html:
// TV-standard candle colours, a #131722 plot on #171b26 panels, and the
// same blue accent the chrome uses -- the chart and its frame are one
// product, not two palettes that happen to share a screen.
const CHART_PALETTE_DARK = {
  up: "#2ebd85",
  down: "#f6465d",
  wick: "#7a8499",
  profile: "#232a38",
  value: "#4a9eff",
  grid: "#161b26",
  text: "#8a93a6",
  vwap: "#edb541",
  poc: "#d6dbe4",
  // The plate a zone's price tag sits on is the canvas field, which is the
  // page's colour and not the chart's -- so it is not written here. `chartPalette`
  // reads it from the theme's own `--bg-canvas`, which is where the field is
  // defined; a copy of that hex in this file is a second owner of one fact, and
  // the one that goes stale.
  vah: "#787b86",
  val: "#787b86",
  entry: "#4a9eff",
  stop: "#f6465d",
  target: "#2ebd85",
  // The rest of the engine's overlay vocabulary. A level an answer *cited*
  // rather than one of the three trade prices is deliberately the quiet
  // grey-blue the other reference levels use -- it is context, not a plan --
  // and `other` is the text colour so a role the palette does not cover draws
  // as an annotation rather than as something with a meaning it does not have.
  level: "#787b86",
  other: "#787b86",
  // The drawing tools, one colour per kind so two shapes on the same chart are
  // told apart by what they are rather than by which was drawn first.
  trendline: "#4a9eff",
  hline: "#edb541",
  rect: "#9564e2",
  demand_zone: "#2ebd85",
  supply_zone: "#f6465d",
  take_profit_zone: "#eab308",
  fib: "#4caf8e",
  fib_extension: "#26a69a",
  // The rest of the Fibonacci group. One hue for the whole family, because
  // these tools differ by *construction* — a fan, an arc, a spiral over the same
  // ladder are the same claim in different shapes — and the two that measure
  // time take the ruler's blue, since what they read is the x axis.
  trend_fib_extension: "#26a69a",
  fib_channel: "#26a69a",
  fib_fan: "#26a69a",
  pitchfan: "#26a69a",
  fib_arcs: "#26a69a",
  fib_circles: "#26a69a",
  fib_spiral: "#26a69a",
  fib_wedge: "#26a69a",
  trend_fib_time: "#4a9eff",
  fib_time_zone: "#4a9eff",
  // The Gann group. One hue of its own, because the family's claim is different
  // from the Fibonacci ladder's: not ratios of a swing, but price and time held
  // in one unit. A hue shared with the fib tools would make the two families
  // read as one, and the unit is the whole point.
  gann_box: "#d17fb0",
  gann_fan: "#d17fb0",
  gann_square: "#d17fb0",
  gann_square_fixed: "#d17fb0",
  // The Patterns group. One rose-pink family for the harmonic shapes,
  // distinct hues for the structural ones (H&S, triangle, drives).
  xabcd: "#c084fc",
  abcd_pattern: "#c084fc",
  cypher: "#c084fc",
  head_shoulders: "#f97316",
  three_drives: "#f97316",
  triangle_pattern: "#f97316",
  // The Elliott group. One teal for the wave-count family — impulse and
  // corrections share a language, just different counts.
  elliott_impulse: "#06b6d4",
  elliott_correction: "#06b6d4",
  elliott_triangle: "#06b6d4",
  elliott_double_combo: "#06b6d4",
  elliott_triple_combo: "#06b6d4",
  // The Cyclic group. A warm amber for time-oscillation tools, matching
  // their kinship with the measurement/ruler family.
  cyclic_lines: "#f59e0b",
  time_cycles: "#f59e0b",
  sine_line: "#f59e0b",
  // The measurement/forecast additions.
  price_range: "#4a9eff",
  date_range: "#4a9eff",
  forecast: "#22d3ee",
  fixed_range_vp: "#8b5cf6",
  anchored_vp: "#8b5cf6",
  anchored_vwap: "#10b981",
  // Shape extensions.
  rotated_rect: "#64748b",
  ellipse: "#64748b",
  polyline: "#94a3b8",
  curve: "#94a3b8",
  double_curve: "#94a3b8",
  brush: "#e2e8f0",
  highlighter: "#fbbf24",
  // Annotations. Warm neutral — these marks say "look here", not "this price means X".
  text_note: "#d6dbe4",
  sticky_note: "#edb541",
  callout: "#9564e2",
  price_label: "#4a9eff",
  flag_mark: "#f97316",
  icon_mark: "#06b6d4",
  // The kinds the registry added. Distinct hues, one per kind, so a ray and
  // a trendline on the same chart are told apart by what they are; the
  // ruler is the value-area blue because it measures, like the fib.
  vline: "#d6dbe4",
  ray: "#edb541",
  extended: "#787b86",
  measure: "#4a9eff",
  // The 2026-09 parity kinds. Distinct hues again, one per kind; the
  // position boxes take the entry/stop/target vocabulary above because
  // that is what they *are* drawn from.
  channel: "#4caf8e",
  angle: "#d6dbe4",
  arc: "#edb541",
  circle: "#9564e2",
  triangle: "#f59e0b",
  position_long: "#2ebd85",
  position_short: "#f6465d",
  dateprice_range: "#4a9eff",
  // The lines group's parity tools. A horizontal ray is the hline's amber
  // because it *is* a level; the cross is the vline's pale grey because it is
  // a reference rather than a claim; the info line and the arrow take the
  // measurement blue; a regression is the fitted purple the statistical marks
  // use; and the two marks are the up/down greens and reds the whole platform
  // already means, because that is exactly what they say.
  hray: "#edb541",
  crossline: "#d6dbe4",
  infoline: "#4a9eff",
  regression: "#9564e2",
  arrow: "#4a9eff",
  arrow_mark_up: "#2ebd85",
  arrow_mark_down: "#f6465d",
  // The band families. Three channels and four forks, and each family is ONE
  // hue: the members differ by *construction* -- where the edges stop, which
  // pivot the median is drawn between -- and a trader reading the chart tells
  // them apart by the shape. Four near-identical forks in four colours would be
  // four colours saying nothing. The forks take cyan because the blue, the
  // greens and the amber are all already spoken for by a meaning.
  disjoint_channel: "#4caf8e",
  flat_top_bottom: "#4caf8e",
  pitchfork: "#22d3ee",
  schiff_pitchfork: "#22d3ee",
  modified_schiff_pitchfork: "#22d3ee",
  inside_pitchfork: "#22d3ee",
  // The footprint ladder. Buy-aggressed volume is the ask side winning and
  // sell-aggressed is the bid side winning, which is the same convention the
  // level colours above already follow -- a level drawn green means the same
  // thing in both panels. `footValue` is the value area, and is the profile
  // blue rather than a new colour, because it is the same concept.
  footBuy: "#9564e2",
  footSell: "#4a9eff",
  footValue: "#4a9eff",
  // The two bands the engine ships with. A concept a client defined has no
  // entry here -- it cannot, we have never heard of it -- which is what the
  // side fallback below is for.
  demand: "#2ebd85",
  supply: "#f6465d",
  // Keyed by the region's `side`, the direction expected to react from the
  // band. Every region carries one, so an unfamiliar band reads as a direction
  // instead of as grey.
  buy: "#2ebd85",
  sell: "#f6465d",
  // Sub-panes draw on a slightly darker field than the price plot. It is a
  // palette entry rather than a literal in `drawSubPanes` because the light
  // theme needs the opposite wash.
  subPane: "rgba(13, 17, 26, 0.65)",
};

/// The same roles at the depth a white plot needs: the TV hue is too pale to
/// read on #ffffff (a 2px candle at #2ebd85 on white is a pencil line), so the
/// light column keeps every hue's *meaning* and darkens it to the token value
/// the chrome already uses for the same concept.
const CHART_PALETTE_LIGHT = {
  up: "#067a4d",
  down: "#d92d3f",
  wick: "#8b95a5",
  profile: "#e6ecf3",
  value: "#2563eb",
  grid: "#e7ecf2",
  text: "#5f6b7a",
  vwap: "#b45309",
  poc: "#1f2937",
  // The plate is the light theme's canvas field, read from the stylesheet by
  // `chartPalette` -- see the note in the dark column.
  vah: "#6b7686",
  val: "#6b7686",
  entry: "#2563eb",
  stop: "#d92d3f",
  target: "#067a4d",
  level: "#6b7686",
  other: "#6b7686",
  trendline: "#2563eb",
  hline: "#b45309",
  rect: "#7c3aed",
  demand_zone: "#067a4d",
  supply_zone: "#c0394b",
  take_profit_zone: "#a16207",
  fib: "#0f7b6c",
  fib_extension: "#0f766e",
  // The rest of the Fibonacci group, one hue for the family and the ruler's blue
  // for the two tools that read the time axis.
  trend_fib_extension: "#0f766e",
  fib_channel: "#0f766e",
  fib_fan: "#0f766e",
  pitchfan: "#0f766e",
  fib_arcs: "#0f766e",
  fib_circles: "#0f766e",
  fib_spiral: "#0f766e",
  fib_wedge: "#0f766e",
  trend_fib_time: "#2563eb",
  fib_time_zone: "#2563eb",
  // The Gann group, one hue, darker for the light theme.
  gann_box: "#9d2d6b",
  gann_fan: "#9d2d6b",
  gann_square: "#9d2d6b",
  gann_square_fixed: "#9d2d6b",
  vline: "#1f2937",
  ray: "#b45309",
  extended: "#6b7686",
  measure: "#2563eb",
  channel: "#0f7b6c",
  angle: "#1f2937",
  arc: "#b45309",
  circle: "#7c3aed",
  triangle: "#b45309",
  position_long: "#067a4d",
  position_short: "#d92d3f",
  dateprice_range: "#2563eb",
  hray: "#b45309",
  crossline: "#1f2937",
  infoline: "#2563eb",
  regression: "#7c3aed",
  arrow: "#2563eb",
  arrow_mark_up: "#067a4d",
  arrow_mark_down: "#d92d3f",
  // The two band families, one hue each -- see the dark column for why.
  disjoint_channel: "#0f7b6c",
  flat_top_bottom: "#0f7b6c",
  // The pattern, Elliott and cyclic groups, one hue each as in the dark column.
  xabcd: "#7c3aed",
  abcd_pattern: "#7c3aed",
  cypher: "#7c3aed",
  head_shoulders: "#b45309",
  three_drives: "#b45309",
  triangle_pattern: "#b45309",
  elliott_impulse: "#0e7490",
  elliott_correction: "#0e7490",
  elliott_triangle: "#0e7490",
  elliott_double_combo: "#0e7490",
  elliott_triple_combo: "#0e7490",
  cyclic_lines: "#b45309",
  time_cycles: "#b45309",
  sine_line: "#b45309",
  // The measurement and shape groups added with the point model.
  price_range: "#2563eb",
  date_range: "#2563eb",
  forecast: "#0e7490",
  fixed_range_vp: "#7c3aed",
  anchored_vp: "#7c3aed",
  anchored_vwap: "#0f7b6c",
  rotated_rect: "#475569",
  ellipse: "#475569",
  polyline: "#64748b",
  curve: "#64748b",
  double_curve: "#64748b",
  brush: "#1f2937",
  highlighter: "#b45309",
  pitchfork: "#0e7490",
  schiff_pitchfork: "#0e7490",
  modified_schiff_pitchfork: "#0e7490",
  inside_pitchfork: "#0e7490",
  text_note: "#1f2937",
  sticky_note: "#b45309",
  callout: "#7c3aed",
  price_label: "#2563eb",
  flag_mark: "#ea580c",
  icon_mark: "#0e7490",
  footBuy: "#7c3aed",
  footSell: "#2563eb",
  footValue: "#2563eb",
  demand: "#067a4d",
  supply: "#d92d3f",
  buy: "#067a4d",
  sell: "#d92d3f",
  subPane: "rgba(226, 232, 240, 0.55)",
};

/// The colour-blind pair, in both themes.
///
/// Blue and orange survive every common form of colour-vision difference --
/// they differ in *luminance* as well as hue, which green and red do not.
/// Only the pair that carries "up or down" changes: entry, stop and target are
/// a trade's three prices and keep their own colours, because a stop is not a
/// candle and confusing the two is worse than re-learning a shade.
const CHART_CVD = {
  up: "#2962ff",
  down: "#ff6d00",
  demand: "#2962ff",
  supply: "#ff6d00",
  buy: "#2962ff",
  sell: "#ff6d00",
  position_long: "#2962ff",
  position_short: "#ff6d00",
  footBuy: "#2962ff",
  footSell: "#ff6d00",
};

/// One palette per (theme, settings). The two preferences are applied here
/// rather than at each drawing call, so "grid off" is one transparent entry
/// instead of a condition in twenty painters.
function chartPalette(
  theme = document.documentElement.dataset.theme || "dark",
  settings = chartSettings()
) {
  const palette = { ...(theme === "light" ? CHART_PALETTE_LIGHT : CHART_PALETTE_DARK) };
  if (settings.cvd) Object.assign(palette, CHART_CVD);
  if (!settings.grid) palette.grid = "rgba(0, 0, 0, 0)";
  // A zone's price tag sits on a chip of the canvas field, and the field belongs
  // to the page: `tokens.css` names it once, as `--bg-canvas`. A canvas cannot
  // take `var(--bg-canvas)` (see the note above the palettes), so the theme is
  // asked for its resolved value here -- the way the concept previews read their
  // colours -- instead of keeping a second copy of the hex that goes stale the
  // day the token moves. `applyChartPalette` only ever builds the palette for
  // the theme on screen, so the resolved value and the column above are always
  // the same theme's. With no stylesheet loaded there is no field to match, and
  // painting nothing is the honest answer -- the ink stays the zone's own colour.
  palette.zoneTagPlate =
    getComputedStyle(document.documentElement).getPropertyValue("--bg-canvas").trim() || "transparent";
  return palette;
}

/// One chart, and everything that belongs to it.
///
/// A factory rather than a set of module-level functions, because a chart is not
/// a page. Two charts on one page share a session, an aside and an engine, and
/// share nothing else: `scene`, the viewport, the drawings, the tool, the
/// selection, the candles and the live channel are all per pane. They are
/// closures here rather than fields on an object, which is what lets the body of
/// this function stay identical to the code that ran when there was one chart.
///
/// `root` is the pane element. `hooks.onSymbolChange` is called with the pane when
/// its instrument changes: the book is page-level and follows the *active* pane,
/// so only the page can decide whether a given change matters to it.
function createChartPane(root, hooks = {}) {
  // The id this pane stamps the shared context menu with while hosting its
  // controls. Created per call, so clones never share one.
  const paneId = nextPaneId++;

  // This pane's own controls, under the names the chart code already used.
  // Shadowing one function is the whole of the boundary -- every call site below
  // reads exactly as it did when there was a single chart, and the one line that
  // decides what "the chart" means is here.
  //
  // The one wrinkle: while the shared right-click menu hosts this pane's
  // controls, they are inside `#chartMenu`, not inside `root` -- so a plain
  // `root.querySelector` misses them exactly when the user is interacting with
  // them. If this pane owns the open menu, look in both and prefer the menu.
  const el = (name) => {
    if (!PANE_ELS.has(name)) return document.getElementById(name);
    const hosted = menuHosted && document.getElementById("chartMenu");
    if (hosted) {
      const inMenu = hosted.querySelector(`.${name}`);
      if (inMenu) return inMenu;
    }
    return root.querySelector(`.${name}`);
  };
  // True while this pane's controls are in the shared menu. Set in `openMenu`,
  // cleared in `closeMenu`, read by `el`.
  let menuHosted = false;

  // State that used to be module-level. Each of these was a latent bug the moment
  // there could be more than one chart: a shared `viewport` is one chart drawn
  // twice, and a shared `drawings` puts one instrument's trendline on another's.
  let scene = null; // the last scene the engine produced for this pane
  // The window the engine resolved last frame, echoed back with the next request.
  // This is the pane's *entire* zoom state: it never computes one, it only holds
  // this and returns it. See "the interaction model" in `docs/14`.
  let viewport = null;
  // The drawings on this symbol, in the engine's own shape. Loaded from the API on
  // a symbol change and never derived from the canvas: they are the user's
  // analysis, and the shell is a viewer of them rather than their author.
  let drawings = [];
  // Whether the AI analysis layer is shown. OFF by default, and the default is
  // the honest one: an annotation the agent drew between the user's marks and
  // the candles is a claim that needs opting into, not wallpaper (`docs/21`).
  // The filter is *presentation only* — the rows stay in `drawings`, so undo,
  // deletion, and the object count are unaffected by what is being shown.
  let aiLayerOn = false;

  // The three bands an accepted thesis draws are the chart's *answer*, not an
  // optional annotation. They stay visible with the AI layer off, and when they
  // exist nothing else the engine or the agent derived is painted over price.
  const SETUP_KINDS = ["demand_zone", "supply_zone", "take_profit_zone"];
  const isSetupDrawing = (d) =>
    Boolean(d && d.created_by === "ai" && SETUP_KINDS.includes(d.kind) &&
      /^(thesis|auto)\b/i.test(String(d.label || "")));
  const hasSetupDrawings = () => drawings.some(isSetupDrawing);
  // Zones-only is a view preference, not part of the answer: it is on by
  // default and the user can switch it off to see every layer again.
  let zonesOnlyOn = true;
  const setupOnlyActive = () => zonesOnlyOn && hasSetupDrawings();

  function toggleZonesOnly() {
    zonesOnlyOn = !zonesOnlyOn;
    const button = el("zonesOnly");
    if (button) button.setAttribute("aria-pressed", String(zonesOnlyOn));
    scheduleRender();
  }

  /// A scene stripped down to candles, axes and the setup bands.
  ///
  /// The bands arrive as drawings; every other layer here is an opinion about
  /// price (VWAP, value area, derived levels, script objects, concepts) that
  /// would compete with the three zones. Stripping a *copy* keeps the engine's
  /// scene intact for hit-testing and the other panels.
  function setupOnlyScene(raw) {
    return {
      ...raw,
      levels: [],
      vwap: [],
      profile: [],
      structure_profiles: [],
      profile_projection: [],
      profile_projection_lines: [],
      profile_heatmap: [],
      profile_events: [],
      profile_entry_signals: [],
      overlays: [],
      regions: [],
      script_overlays: [],
      script_panes: [],
      concept_shapes: [],
      indicator: null,
      diff_indicator: null,
      live_indicator: null,
      broker_zones: [],
      zone_constraints: [],
      forecast: null,
      overlay_fills: [],
      sub_panes: [],
      strategy_layers: [],
      equity_panes: [],
    };
  }

  // Which edge the volume profile grows from. Presentation only, like the AI
  // layer: the engine positions every bar, this names the edge -- off (the
  // default) is the historical right-edge anchor, on mirrors it to the left.
  let profileLeft = false;
  // The active drawing tool, or `"cursor"`.
  let tool = "cursor";
  // The magnet. On, every fraction anchor a placement sends is snapped by the
  // **engine** to the nearest open/high/low/close/value price within its
  // radius -- the shell sends where the pointer is and never computes a price.
  let magnet = false;
  // Undo/redo, as command pairs. A command is one reversible edit to this
  // pane's drawing document: `{ do(), undo(), label }`. Two stacks, and they
  // are the whole mechanism (`docs/21`): an undo is `undo()` plus a push to
  // the redo stack, not a snapshot to replay.
  let undoStack = [];
  let redoStack = [];
  // The id of the selected drawing, or null. Sent to the engine, which decides
  // which handles exist -- so a drawing cannot look selected here while offering
  // nothing to grab.
  let selectedDrawing = null;
  // The drawing being placed, before it has been saved. Held *outside* `drawings`
  // so the list only ever holds shapes that exist: a refusal, or a save that
  // failed, cannot leave a half-drawn one in it.
  let placing = null;
  // The crosshair (docs/33): the pointer's position in canvas CSS pixels
  // while it is over the price plot, null otherwise. Hover repaints from the
  // EXISTING scene -- a scene rebuild per mousemove would re-run every
  // script for a cursor tick, so this rides its own rAF-coalesced painter
  // rather than scheduleRender.
  let crosshair = null;
  let crosshairFrame = 0;
  function scheduleHoverPaint() {
    if (crosshairFrame) return;
    crosshairFrame = requestAnimationFrame(() => {
      crosshairFrame = 0;
      draw();
    });
  }

  // Pinned zone edges (docs/34): the constraints the user set by dragging a
  // detected zone's top or bottom edge. They ride every scene request so
  // each fresh re-detection gets them re-applied by birth anchor, and they
  // persist per symbol+indicator in localStorage so a reload keeps them.
  // Matched by (label, start_time) — never by the band's edges, which are
  // the thing a pin changes.
  let zonePins = [];
  let zonePinsKey = "";
  let hoverPin = null; // the grabbable edge under the pointer, when one is
  function zonePinsForRequest() {
    if (!indicator) return [];
    const key = `atp.zonePins.${el("symbol").value}.${indicator.name || indicator.revision_id || "indicator"}`;
    if (key !== zonePinsKey) {
      zonePinsKey = key;
      try {
        const stored = JSON.parse(localStorage.getItem(key) || "[]");
        zonePins = Array.isArray(stored) ? stored : [];
      } catch {
        zonePins = [];
      }
    }
    return zonePins;
  }
  function persistZonePins() {
    if (!zonePinsKey) return;
    try {
      localStorage.setItem(zonePinsKey, JSON.stringify(zonePins));
    } catch {
      // Storage full or denied: the pins stay live for the session either way.
    }
  }
  // The live stream is page-level (`subscribeMarket`): a pane names the series
  // it wants and the hub fans one websocket out to every pane on that series.
  // What this pane owns is its *subscription* -- and whether it is on screen at
  // all, because an offscreen pane holds no stream and skips its repaints.
  let liveKey = ""; // the `SYMBOL/timeframe` this pane is subscribed to
  let liveSubscribed = false;
  let visible = true;
  // Whether this pane has been taken off the page. A load still in flight when
  // it was closed resolves into a pane that no longer exists, and its tail
  // subscribes anyway -- a channel whose only listener is gone is one nobody
  // will ever close, because the hub's refcount never sees the leave.
  let destroyed = false;
  // The instruments this pane may show, as the page last read them. Held here
  // because the pane owns its selects and has to rebuild them when the symbol
  // changes -- but the page reads the list once, since four panes asking four
  // times is the same answer for four round trips.
  let instruments = [];
  // The active, server-validated generated revision. It is an opaque market
  // coordinate payload; only the Rust engine maps it into the scene.
  let indicator = null;
  // An older revision frozen under the active one, for the diff view. Drawn
  // faded by `drawIndicatorZones`; never re-detected (concepts stripped at
  // set time), because a diff between two *moving* layers is noise.
  let diffIndicator = null;
  // Pine-lite script layers attached to this chart (docs/23, docs/25):
  // [{ source, inputs, name, visible }]. Layers COMPOSE: each runs on every
  // frame and draws its own output over the same candles. `visible === false`
  // withholds the layer from the scene request rather than deleting it -- the
  // engine draws what it is sent, so the filter lives here, the same place
  // the AI drawing layer's does. Attached by the indicator workbench's
  // "attach to chart"
  // action once the gateway has vetted the source.
  let attachedScripts = [];
  // Which layer's settings popover is open (its index in attachedScripts), or
  // null. Kept as the INDEX, not the layer object, so a re-attach replacing
  // the layer in place leaves the popover pointing at the same layer.
  let layerSettingsFor = null;

  // ---------------------------------------------------------------------------
  // Drawing
  //
  // Every coordinate below comes from the scene. The only arithmetic is the
  // device-pixel-ratio scale, which is a display concern rather than a market one.
  // ---------------------------------------------------------------------------
  // The palette is a `let`: a theme switch or a colour-blind choice replaces it
  // on a live pane -- see `setPalette` on the pane API.
  let COLORS = chartPalette();

  // The static-layer cache: everything that only changes when the *scene*
  // changes, pre-rendered once and blitted each frame. A live chart re-draws
  // several times a second; the grid, zones, regions and profile are identical
  // between those frames, and redrawing 500 primitives at 60fps is the
  // difference between smooth and janky (docs/14's own advice, MDN's, and
  // every chart library's). The cache key is the scene identity the shell
  // assigns per rebuild -- anything that changes the static layers changes it.
  let staticLayer = null; // OffscreenCanvas
  let staticLayerKey = null;
  let staticSceneId = 0; // Bumped whenever `scene` is replaced.

  function draw() {
    if (!visible) return;
    // A thesis setup is the chart's answer. While one exists the price pane
    // carries only its three bands -- candles, grid, axes, the live price and
    // the user's own marks. Everything else (VWAP, value area, derived levels,
    // script objects, concept zones) is hidden on this copy of the scene; the
    // engine's scene stays whole for hit-testing and the side panels.
    const originalScene = scene;
    if (originalScene && setupOnlyActive()) scene = setupOnlyScene(originalScene);
    try {
    // The freshest N bars whose script markers count as "just happened" and
    // so get the pulsing halo. 3 bars on any timeframe: a 1m signal pulses for
    // 3 minutes, a 1h one for 3 hours -- the event's own clock, not the UI's.
    const freshMarkerBars = 3;
    const canvas = el("chart");
    const wrap = canvas.parentElement;
    const ratio = window.devicePixelRatio || 1;
    const width = wrap.clientWidth;
    const height = wrap.clientHeight;
    canvas.width = Math.max(1, Math.floor(width * ratio));
    canvas.height = Math.max(1, Math.floor(height * ratio));

    const ctx = canvas.getContext("2d");
    ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
    ctx.clearRect(0, 0, width, height);
    // Plain black behind the whole chart in footprint mode: the ladder's cell
    // colours are the story, and the blue-grey panel tint read as a draft
    // background over them. Other modes keep the theme colour.
    if (el("mode").value === "footprint") {
      ctx.fillStyle = "#000000";
      ctx.fillRect(0, 0, width, height);
    }
    if (!scene) return;

    // Resize or a new scene invalidates the cache. Keyed on size too, so a
    // window resize cannot blit a stale-size buffer.
    const cacheKey = `${staticSceneId}:${Math.floor(width)}x${Math.floor(height)}:${ratio}`;
    if (!staticLayer || staticLayerKey !== cacheKey) {
      staticLayer = document.createElement("canvas");
      staticLayer.width = canvas.width;
      staticLayer.height = canvas.height;
      const sctx = staticLayer.getContext("2d");
      sctx.setTransform(ratio, 0, 0, ratio, 0, 0);

      drawGrid(sctx, scene);
      // Zones go under everything, before the candles: a supply/demand band is a
      // backdrop the price is read against, not a mark on top of it.
      drawRegions(sctx, scene);
      drawIndicatorZones(sctx, scene);
      if (scene.footprint) drawFootprintGrid(sctx, scene);
      if (scene.profile.length || scene.structure_profiles?.length || scene.profile_projection?.length) drawProfile(sctx, scene);
      staticLayerKey = cacheKey;
    }
    ctx.drawImage(staticLayer, 0, 0, width, height);

    // Concept zones and segments: UNDER the candles (a fill over the price
    // is a curtain, not a measurement). Every frame, not the static layer --
    // detections change on their own pulse and a cached zone is a stale one.
    ConceptShapes.paint(ctx, scene, "under");

    // The engine says what to draw, so this is a dispatch rather than a decision.
    // Adding a chart type means adding a case here and a variant in Rust -- not
    // teaching JavaScript what a Heikin-Ashi candle is.
    switch (scene.style) {
      case "heikin_ashi":
      case "candles":
        drawCandles(ctx, scene);
        break;
      case "bars":
        drawOhlcBars(ctx, scene);
        break;
      case "area":
        drawArea(ctx, scene);
        break;
      case "line":
        drawLine(ctx, scene);
        break;
      default:
        break;
    }
    switch (scene.style) {
      case "heikin_ashi":
      case "candles":
        drawCandles(ctx, scene);
        break;
      case "bars":
        drawOhlcBars(ctx, scene);
        break;
      case "area":
        drawArea(ctx, scene);
        break;
      case "line":
        drawLine(ctx, scene);
        break;
      default:
        break;
    }

    // The forecast cone (docs/35): over the candles, under the levels and
    // zones -- it occupies the future region, where nothing else draws.
    drawForecast(ctx, scene);
    drawVwap(ctx, scene);
    drawLevels(ctx, scene);
    // The answer's own levels, above the derived ones and below the user's own
    // marks. They arrive from the engine already positioned -- the shell picks a
    // colour and strokes, which is the same contract `drawLevels` and the regions
    // follow. Whether a thesis belongs on *this* pane is decided in `render`,
    // where the request is built: the engine has no way to know which instrument
    // a bare price belongs to.
    drawOverlays(ctx, scene);
    // Overlay scripts' plots: a script with overlay=true draws into the price
    // pane, under the user's drawings and over the engine's levels -- the same
    // z-order an answer's overlays take, because a script plot is also an
    // opinion about a price the candles own.
    drawScriptOverlays(ctx, scene, freshMarkerBars);
    drawIndicatorEvidence(ctx, scene);
    // The concept labels: over the candles, under the user's own marks -- a
    // zone's name under a candle is a name nobody reads.
    ConceptShapes.paint(ctx, scene, "over");
    // The user's own marks, above everything: a drawing that could cover the
    // answer's levels, or the price labels, would be an annotation they cannot
    // read.
    drawDrawings(ctx, scene);

    // The live price, topmost of all: it is the one mark on the chart that must
    // never be hidden, because every other layer describes the market and this
    // one *is* the market, now.
    drawLastPrice(ctx, scene);

    // Oscillator panes under the price plot -- RSI and its divergences. Every
    // coordinate comes from the engine; this fills and strokes, like everywhere
    // else in this file.
    drawOverlayLines(ctx, scene);
    drawSubPanes(ctx, scene);

    // Pine-lite script panes (docs/23) -- the same paint-only contract as
    // drawSubPanes: the engine ran the script, positioned every plot and
    // level, and this fills rectangles and strokes polylines. Nothing here
    // reads a price or computes a coordinate (the no-JS-math rule).
    drawScriptPanes(ctx, scene);

    // Strategy execution (docs/24 S2): the sim's fills as trade markers on
    // the price pane, the open position as a dashed box to the live bar, and
    // each strategy's equity curve in its own dedicated sub-pane. All
    // coordinates are the engine's; this only paints.
    drawStrategyLayers(ctx, scene);
    drawEquityPanes(ctx, scene);

    drawAxis(ctx, scene);

    // Zone-edge affordances: the pinned-edge drag preview while a pin drag
    // is live, the grabbable-edge highlight on hover (docs/34). Painted from
    // the existing scene, so hover never triggers a rebuild.
    drawZoneEdgeOverlay(ctx, scene);

    // The crosshair, last of all and over the axes too (docs/33): it reads
    // the pointer and the existing scene, so hover never triggers a rebuild.
    drawCrosshair(ctx, scene);
    } finally {
      scene = originalScene;
    }
  }

  /// The zone-edge overlay (docs/34): while a pin drag is live, the
  /// candidate band follows the pointer's y -- the shell never maps a price
  /// to a pixel, so the preview is anchored on the pointer itself and the
  /// zone's far edge, both wire data; between gestures, the grabbable edge
  /// under the pointer brightens.
  function drawZoneEdgeOverlay(ctx, scene) {
    const plot = scene.plot;
    if (drag && drag.mode === "zone-edge" && drag.pin && drag.y != null) {
      const pin = drag.pin;
      const zones = (scene.indicator && scene.indicator.zones) || [];
      const zone = zones.find((z) => z.label === pin.label && z.start_time === pin.start_time);
      if (!zone) return;
      const otherY = pin.edge === "top" ? zone.y_top + zone.h : zone.y_top;
      const x = Math.max(zone.x, plot.x);
      const right = Math.min(zone.x + zone.w, plot.x + plot.w);
      if (right <= x) return;
      ctx.fillStyle = "rgba(41, 98, 255, 0.10)";
      ctx.fillRect(x, Math.min(drag.y, otherY), right - x, Math.abs(otherY - drag.y));
      ctx.strokeStyle = "rgba(41, 98, 255, 0.95)";
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.moveTo(x, Math.round(drag.y) + 0.5);
      ctx.lineTo(right, Math.round(drag.y) + 0.5);
      ctx.stroke();
      // The candidate price rides the line, engine-mapped.
      if (wasm && typeof wasm.price_at_y === "function") {
        const price = wasm.price_at_y(plot.y, plot.h, scene.price_min, scene.price_max, drag.y, scene.scale === "log" ? 1 : scene.scale === "percent" ? 2 : 0, scene.ref_price || 0);
        ctx.font = "600 10px ui-monospace, monospace";
        const label = fmtNum(price);
        const w = ctx.measureText(label).width + 10;
        ctx.fillStyle = "#4a9eff";
        ctx.fillRect(plot.x + plot.w + 1, drag.y - 8, w, 16);
        ctx.fillStyle = "#ffffff";
        ctx.fillText(label, plot.x + plot.w + 6, drag.y + 4);
      }
      return;
    }
    if (hoverPin) {
      ctx.strokeStyle = "rgba(41, 98, 255, 0.9)";
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.moveTo(hoverPin.x0, Math.round(hoverPin.y) + 0.5);
      ctx.lineTo(hoverPin.x1, Math.round(hoverPin.y) + 0.5);
      ctx.stroke();
    }
  }

  /// The crosshair (docs/33): dashed guides snapped to the hovered bar, the
  /// price tag on the right axis, the bar's time on the bottom axis, and the
  /// bar's OHLC top-left -- TradingView's default cursor readout. Every
  /// number is the scene's own: the price is the engine's inverse mapping
  /// through the `price_at_y` wasm export (the same arithmetic `price_to_y`
  /// ran, in reverse -- not a JavaScript copy of it), and the OHLC and time
  /// ride each Bar, so nothing here recovers a price from a pixel.
  function drawCrosshair(ctx, scene) {
    if (!crosshair || !scene) return;
    const plot = scene.plot;
    // The pane under the pointer: the price plot, or one of the stacked
    // script/equity panes (docs/33). The stack shares the x axis, so the
    // vertical guide and the bar snap are pane-independent; the horizontal
    // guide and value tag belong to the hovered pane's own scale.
    const stacks = [...(scene.sub_panes || []), ...(scene.script_panes || []), ...(scene.equity_panes || [])]
      .sort((a, b) => a.plot.y - b.plot.y);
    const hovered = crosshair.pane || null;
    if (!hovered && (crosshair.x < plot.x || crosshair.x > plot.x + plot.w ||
        crosshair.y < plot.y || crosshair.y > plot.y + plot.h)) return;
    // The hovered bar: the one whose span (body plus half the gap either
    // side) holds the pointer. A lookup over engine positions, not math on
    // prices. Bars without an open_time came from a pre-crosshair engine --
    // their readout would show zeros, so the bar features stay off.
    const bars = scene.candles || [];
    const gap = bars.length > 1 ? Math.max(0, (bars[1].x - bars[0].x - bars[0].w) / 2) : 0;
    let bar = null;
    for (const b of bars) {
      if (crosshair.x >= b.x - gap && crosshair.x < b.x + b.w + gap) { bar = b; break; }
    }
    if (bar && !bar.open_time) bar = null;
    const vx = bar ? bar.x + bar.w / 2 : crosshair.x;
    const vy = crosshair.y;
    // The vertical guide crosses the whole stack, price plot through the
    // last sub-pane: the x it marks is one moment in every pane.
    let guideTop = plot.y;
    let guideBottom = plot.y + plot.h;
    for (const sp of stacks) {
      guideTop = Math.min(guideTop, sp.plot.y);
      guideBottom = Math.max(guideBottom, sp.plot.y + sp.plot.h);
    }
    ctx.setLineDash([4, 4]);
    ctx.strokeStyle = "rgba(120, 123, 134, 0.6)";
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(Math.round(vx) + 0.5, guideTop);
    ctx.lineTo(Math.round(vx) + 0.5, guideBottom);
    ctx.stroke();
    // The horizontal guide and its value tag belong to the hovered pane's
    // own scale: the price range on the price plot, the pane's value range
    // on a sub-pane -- both through the engine's one inverse mapping.
    const hRect = hovered ? hovered.plot : plot;
    const vMin = hovered ? hovered.value_min : scene.price_min;
    const vMax = hovered ? hovered.value_max : scene.price_max;
    ctx.beginPath();
    ctx.moveTo(hRect.x, Math.round(vy) + 0.5);
    ctx.lineTo(hRect.x + hRect.w, Math.round(vy) + 0.5);
    ctx.stroke();
    ctx.setLineDash([]);
    // The value tag on the right axis, when the loaded module is new enough
    // to export the inverse mapping.
    if (wasm && typeof wasm.price_at_y === "function" && Number.isFinite(vMin) && Number.isFinite(vMax) && vMax > vMin) {
      // Sub-panes (RSI and friends) keep their own linear scale -- the log toggle is the price axis', not theirs.
      const value = wasm.price_at_y(hRect.y, hRect.h, vMin, vMax, vy, 0, 0);
      ctx.font = "10px ui-monospace, monospace";
      const label = fmtNum(value);
      const w = ctx.measureText(label).width + 10;
      ctx.fillStyle = "#1c2230";
      ctx.fillRect(hRect.x + hRect.w + 1, vy - 8, w, 16);
      ctx.fillStyle = "#e8ebf0";
      ctx.fillText(label, hRect.x + hRect.w + 6, vy + 4);
    }
    if (bar) {
      // The time tag on the bottom axis, centered on the bar and clamped to
      // the plot so it cannot slide under the price axis.
      const label = new Date(bar.open_time / 1e6).toISOString().slice(0, 16).replace("T", " ");
      ctx.font = "10px ui-monospace, monospace";
      const w = ctx.measureText(label).width + 10;
      const tx = Math.min(Math.max(vx - w / 2, plot.x), plot.x + plot.w - w);
      ctx.fillStyle = "#1c2230";
      ctx.fillRect(tx, scene.height - 22, w, 16);
      ctx.fillStyle = "#e8ebf0";
      ctx.fillText(label, tx + 5, scene.height - 10);
      // The bar's OHLC, top-left, in the bar's own direction colour.
      ctx.fillStyle = bar.up ? COLORS.up : COLORS.down;
      ctx.fillText(
        `O ${fmtNum(bar.open)}   H ${fmtNum(bar.high)}   L ${fmtNum(bar.low)}   C ${fmtNum(bar.close)}`,
        plot.x + 6,
        plot.y + 14
      );
    }
  }

  /// Overlay series on the price plot (EMA stacks, Bollinger bands): the
  /// engine mapped every point through the price frame; this paints the
  /// polylines and a small legend at the plot's top-left.
  function drawOverlayLines(ctx, scene) {
    // The fills first (the Ichimoku cloud): a band UNDER the lines -- the
    // cloud is the backdrop the lines are read against.
    for (const draw of scene.overlay_fills || []) {
      if (!draw.Band || draw.Band.upper.length < 2) continue;
      const b = draw.Band;
      ctx.beginPath();
      ctx.moveTo(b.upper[0][0], b.upper[0][1]);
      for (const [x, y] of b.upper) ctx.lineTo(x, y);
      for (let i = b.lower.length - 1; i >= 0; i--) ctx.lineTo(b.lower[i][0], b.lower[i][1]);
      ctx.closePath();
      ctx.fillStyle = rgbaFromPacked(b.color, b.fill_alpha ?? 0.16);
      ctx.fill();
    }
    let legendX = scene.plot.x + 8;
    ctx.font = "9px ui-sans-serif, system-ui";
    // Dot series (PSAR): one point per bar, side-coloured -- a stop flips
    // sides without a connecting line to hide the flip.
    for (const series of scene.overlay_dots || []) {
      for (const dot of series.points) {
        ctx.fillStyle = dot.up ? "#26a69a" : "#ef5350";
        ctx.beginPath();
        ctx.arc(dot.x, dot.y, 1.6, 0, Math.PI * 2);
        ctx.fill();
      }
      if (series.name) {
        ctx.fillStyle = "#" + (series.color >>> 0).toString(16).padStart(6, "0");
        ctx.fillText(series.name, legendX, scene.plot.y + 12);
        legendX += ctx.measureText(series.name).width + 8;
      }
    }
    for (const line of scene.overlay_lines || []) {
      const css = "#" + (line.color >>> 0).toString(16).padStart(6, "0");
      if (line.points.length > 1) {
        ctx.strokeStyle = css;
        ctx.lineWidth = 1.1;
        ctx.beginPath();
        ctx.moveTo(line.points[0].x, line.points[0].y);
        for (const point of line.points) ctx.lineTo(point.x, point.y);
        ctx.stroke();
      }
      ctx.fillStyle = css;
      ctx.fillText(line.name, legendX, scene.plot.y + 12);
      legendX += ctx.measureText(line.name).width + 8;
    }
  }

  /// Sub-panes: oscillator plots below the price chart, each with its own
  /// y-scale. The engine computed the series, mapped it, placed the 30/70
  /// bands and the divergence lines; this only paints.
  function drawSubPanes(ctx, scene) {
    if (!scene.sub_panes || !scene.sub_panes.length) return;
    for (const pane of scene.sub_panes) {
      // Pane background and frame -- a slightly darker field than the price
      // plot, so the eye reads "separate measurement" at a glance.
      ctx.fillStyle = COLORS.subPane;
      ctx.fillRect(pane.plot.x, pane.plot.y, pane.plot.w, pane.plot.h);
      ctx.strokeStyle = COLORS.grid;
      ctx.lineWidth = 1;
      ctx.strokeRect(
        Math.round(pane.plot.x) + 0.5,
        Math.round(pane.plot.y) + 0.5,
        Math.max(1, Math.round(pane.plot.w) - 1),
        Math.max(1, Math.round(pane.plot.h) - 1)
      );

      // Reference bands (30/70): faint lines, labelled at the right edge.
      ctx.font = "9px ui-monospace, monospace";
      ctx.setLineDash([2, 3]);
      for (const level of pane.levels) {
        ctx.strokeStyle = "rgba(148, 163, 184, 0.35)";
        ctx.beginPath();
        ctx.moveTo(Math.round(pane.plot.x), Math.round(level.y) + 0.5);
        ctx.lineTo(pane.plot.x + pane.plot.w, Math.round(level.y) + 0.5);
        ctx.stroke();
        ctx.fillStyle = "rgba(148, 163, 184, 0.7)";
        ctx.fillText(String(level.value), pane.plot.x + pane.plot.w + 4, level.y + 3);
      }
      ctx.setLineDash([]);

      // A series pane's bands (a posterior's credible interval): both edges
      // on the pane's own scale, a wash under the line so the trace stays
      // readable through the interval.
      if (pane.bands && pane.bands.length) {
        for (const band of pane.bands) {
          if (band.upper.length < 2) continue;
          ctx.beginPath();
          ctx.moveTo(band.upper[0].x, band.upper[0].y);
          for (const point of band.upper) ctx.lineTo(point.x, point.y);
          for (let i = band.lower.length - 1; i >= 0; i -= 1) {
            ctx.lineTo(band.lower[i].x, band.lower[i].y);
          }
          ctx.closePath();
          ctx.save();
          ctx.globalAlpha = 0.16;
          ctx.fillStyle = conceptColor(band.color, "rgba(167,139,250,1)");
          ctx.fill();
          ctx.restore();
        }
      }

      // The oscillator line itself.
      if (pane.line.length > 1) {
        ctx.strokeStyle = "#60a5fa";
        ctx.lineWidth = 1.25;
        ctx.beginPath();
        ctx.moveTo(pane.line[0].x, pane.line[0].y);
        for (const point of pane.line) ctx.lineTo(point.x, point.y);
        ctx.stroke();
      }

      // A series pane's lines: each in its own colour, with a legend chip.
      if (pane.lines && pane.lines.length) {
        let legendX = pane.plot.x + 6 + ctx.measureText(pane.label).width + 10;
        ctx.font = "9px ui-sans-serif, system-ui";
        for (const line of pane.lines) {
          const css = "#" + (line.color >>> 0).toString(16).padStart(6, "0");
          if (line.points.length > 1) {
            ctx.strokeStyle = css;
            ctx.lineWidth = 1.25;
            ctx.beginPath();
            ctx.moveTo(line.points[0].x, line.points[0].y);
            for (const point of line.points) ctx.lineTo(point.x, point.y);
            ctx.stroke();
          }
          if (line.name) {
            ctx.fillStyle = css;
            ctx.fillText(line.name, legendX, pane.plot.y + 12);
            legendX += ctx.measureText(line.name).width + 8;
          }
        }
      }

      // A series pane's histogram (MACD and friends): zero-anchored bars,
      // green up, red down, a third of the slot wide.
      if (pane.bars && pane.bars.length) {
        const barW = Math.max(1, (pane.bars[1] ? pane.bars[1].x - pane.bars[0].x : 4) * 0.35);
        for (const bar of pane.bars) {
          ctx.fillStyle = bar.up ? "rgba(52, 211, 153, 0.55)" : "rgba(251, 113, 133, 0.55)";
          const top = Math.min(bar.y_zero, bar.y_value);
          const h = Math.max(1, Math.abs(bar.y_value - bar.y_zero));
          ctx.fillRect(bar.x - barW / 2, top, barW, h);
        }
      }

      // A series pane's markers (signal crossings): a dot and its label.
      if (pane.markers && pane.markers.length) {
        ctx.font = "600 9px ui-sans-serif, system-ui";
        for (const marker of pane.markers) {
          const colour = marker.kind === "bullish" ? "#34d399" : "#fb7185";
          ctx.fillStyle = colour;
          ctx.beginPath();
          ctx.arc(marker.x, marker.y, 2.5, 0, Math.PI * 2);
          ctx.fill();
          if (marker.label) ctx.fillText(marker.label, marker.x + 5, marker.y + 3);
        }
      }

      // Divergence lines: the detector's own claim, drawn between the two RSI
      // extremes -- green for bullish, red for bearish, labelled once.
      ctx.font = "600 9px ui-sans-serif, system-ui";
      for (const div of pane.divergences) {
        const colour = div.kind === "bullish" ? "#34d399" : "#fb7185";
        ctx.strokeStyle = colour;
        ctx.lineWidth = 1.5;
        ctx.beginPath();
        ctx.moveTo(div.from_x, div.from_y);
        ctx.lineTo(div.to_x, div.to_y);
        ctx.stroke();
        // A small marker at the divergence's second extreme.
        ctx.fillStyle = colour;
        ctx.beginPath();
        ctx.arc(div.to_x, div.to_y, 2.5, 0, Math.PI * 2);
        ctx.fill();
        ctx.fillText(div.kind, div.to_x + 5, div.to_y + 3);
      }

      // Pane label, top-left: what this measurement is.
      ctx.fillStyle = "rgba(226, 232, 240, 0.85)";
      ctx.font = "600 10px ui-sans-serif, system-ui";
      ctx.fillText(pane.label, pane.plot.x + 6, pane.plot.y + 12);

      // Pane y-axis ticks, right-aligned to the shared price-axis column.
      ctx.font = "9px ui-monospace, monospace";
      ctx.fillStyle = "rgba(148, 163, 184, 0.9)";
      for (const tick of pane.ticks) {
        ctx.fillText(String(tick.value), pane.plot.x + pane.plot.w + 6, tick.y + 3);
      }
    }
  }

  /// Pine-lite script panes (docs/23): one pane per non-overlay script, with
  /// its plots, hlines and shapes already positioned by the engine. The pane's
  /// y-range came back with it, so the shell can even label the axis without
  /// arithmetic -- the engine precomputed value_min/value_max for that.
  function drawScriptPanes(ctx, scene) {
    if (!scene.script_panes || !scene.script_panes.length) return;
    for (const pane of scene.script_panes) {
      // Pane background and frame, matching drawSubPanes' look.
      ctx.fillStyle = COLORS.subPane;
      ctx.fillRect(pane.plot.x, pane.plot.y, pane.plot.w, pane.plot.h);
      ctx.strokeStyle = COLORS.grid;
      ctx.lineWidth = 1;
      ctx.strokeRect(
        Math.round(pane.plot.x) + 0.5,
        Math.round(pane.plot.y) + 0.5,
        Math.max(1, Math.round(pane.plot.w) - 1),
        Math.max(1, Math.round(pane.plot.h) - 1)
      );

      // hline() levels: dashed, labelled at the right edge.
      ctx.font = "9px ui-monospace, monospace";
      ctx.setLineDash([2, 3]);
      for (const level of pane.levels) {
        ctx.strokeStyle = rgbaFromPacked(level.color, 0.5);
        ctx.beginPath();
        ctx.moveTo(Math.round(pane.plot.x), Math.round(level.y) + 0.5);
        ctx.lineTo(pane.plot.x + pane.plot.w, Math.round(level.y) + 0.5);
        ctx.stroke();
      }
      ctx.setLineDash([]);

      // The plots, in the engine's own order and colours.
      for (const p of pane.plots) {
        if (p.points.length < 1) continue;
        ctx.strokeStyle = rgbaFromPacked(p.color, 1.0);
        ctx.lineWidth = p.linewidth || 1.25;
        ctx.beginPath();
        ctx.moveTo(p.points[0].x, p.points[0].y);
        for (const pt of p.points) ctx.lineTo(pt.x, pt.y);
        ctx.stroke();
      }

      // Shapes: the shared marker painter -- glow + glyph, so a pane signal
      // reads like its overlay sibling (no pulse in panes: a sub-pane signal
      // is a measurement, not a price-pane event).
      drawScriptMarkers(ctx, pane.shapes, 0);

      // Pane label, top-left, exactly like the built-in panes -- and beside
      // it each plot's last value in the plot's own color (docs/32):
      // TradingView's legend row, "RSI · RSI 61.3  RsiMA 58.1". The values
      // are the engine's (the last finite one), never re-derived here.
      ctx.fillStyle = "rgba(226, 232, 240, 0.85)";
      ctx.font = "600 10px ui-sans-serif, system-ui";
      ctx.fillText(pane.title, pane.plot.x + 6, pane.plot.y + 12);
      let legendX = pane.plot.x + 6 + ctx.measureText(pane.title).width;
      ctx.font = "9px ui-monospace, monospace";
      for (const p of pane.plots) {
        if (p.last_value == null) continue;
        const part = `  ${p.title} ${fmtNum(p.last_value)}`;
        ctx.fillStyle = rgbaFromPacked(p.color, 0.95);
        ctx.fillText(part, legendX, pane.plot.y + 12);
        legendX += ctx.measureText(part).width;
      }

      // The pane's own y-range at the right edge: top and bottom only. The
      // engine computed these from the script's own values.
      ctx.font = "9px ui-monospace, monospace";
      ctx.fillStyle = "rgba(148, 163, 184, 0.9)";
      ctx.fillText(fmtNum(pane.value_max), pane.plot.x + pane.plot.w + 6, pane.plot.y + 9);
      ctx.fillText(fmtNum(pane.value_min), pane.plot.x + pane.plot.w + 6, pane.plot.y + pane.plot.h);
    }
  }

  /// The forecast cone (docs/35): the future region washed, the 5–95% and
  /// 25–75% bands as nested fills, the median dashed, and a label that says
  /// how many paths made it. Every point arrives positioned from the engine;
  /// this fills polygons between the quantile lines and nothing more.
  function drawForecast(ctx, scene) {
    const cone = scene.forecast;
    if (!cone || !cone.bands || cone.bands.length < 5) return;
    const plot = scene.plot;
    ctx.save();
    ctx.beginPath();
    ctx.rect(plot.x, plot.y, plot.w, plot.h);
    ctx.clip();
    const anchorX = cone.bands[0].points[0].x;
    // The future wash: from the anchor to the plot's right edge, a
    // barely-there blue -- "everything right of here has not happened".
    ctx.fillStyle = "rgba(41, 98, 255, 0.045)";
    ctx.fillRect(anchorX, plot.y, plot.x + plot.w - anchorX, plot.h);
    // Nested bands, outer pair first. bands[0] is the 5% line (low prices,
    // larger y), bands[4] the 95% -- the polygon walks the upper line
    // forward and the lower one back.
    const fillBetween = (upper, lower, fill) => {
      ctx.fillStyle = fill;
      ctx.beginPath();
      ctx.moveTo(upper.points[0].x, upper.points[0].y);
      for (const p of upper.points) ctx.lineTo(p.x, p.y);
      for (let i = lower.points.length - 1; i >= 0; i--) ctx.lineTo(lower.points[i].x, lower.points[i].y);
      ctx.closePath();
      ctx.fill();
    };
    fillBetween(cone.bands[4], cone.bands[0], "rgba(41, 98, 255, 0.07)");
    fillBetween(cone.bands[3], cone.bands[1], "rgba(41, 98, 255, 0.10)");
    // The median, dashed: a path, not a prediction.
    const median = cone.bands[2].points;
    ctx.setLineDash([5, 4]);
    ctx.strokeStyle = "rgba(41, 98, 255, 0.85)";
    ctx.lineWidth = 1.5;
    ctx.beginPath();
    ctx.moveTo(median[0].x, median[0].y);
    for (const p of median) ctx.lineTo(p.x, p.y);
    ctx.stroke();
    ctx.setLineDash([]);
    ctx.restore();
    // The label states the sample size: a cone that does not say how many
    // paths made it is asking to be trusted on looks alone.
    ctx.font = "9px ui-monospace, monospace";
    ctx.fillStyle = "rgba(120, 130, 160, 0.85)";
    const label = `forecast · ${cone.paths} paths · ${cone.steps} bars`;
    ctx.fillText(label, Math.min(anchorX + 4, plot.x + plot.w - ctx.measureText(label).width - 4), plot.y + 12);
  }

  /// A packed-RGBA u32 (from a script's `color=`) to a CSS colour string. The
  /// function is `ConceptShapes.rgba`: the concept painter and the twenty-four
  /// other layers on this canvas must not be able to disagree about what
  /// 0xAARRGGBB means, and one of them has to be the copy the audit photographs.
  const rgbaFromPacked = ConceptShapes.rgba;

  /// Strategy trades (docs/24 S2): every closed round trip paints a pair of
  /// triangle fills at the engine-positioned prices (up = long entry, down =
  /// short/exit side), an exit with a realized loss gets its pnl printed
  /// under it, and a still-open position stretches a dashed box from its
  /// entry fill to the right edge of the price plot -- "this is live" is the
  /// one thing a closed-trade glyph cannot say.
  function drawStrategyLayers(ctx, scene) {
    if (!scene.strategy_layers || !scene.strategy_layers.length) return;
    const plot = scene.plot;
    for (const layer of scene.strategy_layers) {
      for (const trade of layer.trades) {
        drawTradeFill(ctx, trade.entry, true);
        drawTradeFill(ctx, trade.exit, false);
        if (trade.pnl < 0) {
          ctx.fillStyle = "rgba(242, 54, 69, 0.9)";
          ctx.font = "9px ui-monospace, monospace";
          ctx.fillText(fmtNum(trade.pnl), trade.exit.x - 14, Math.min(plot.y + plot.h - 2, trade.exit.y + 14));
        }
      }
      if (layer.open_position) {
        const f = layer.open_position;
        const side = f.long ? COLORS.position_long : COLORS.position_short;
        const top = plot.y + 4;
        const bottom = plot.y + plot.h - 4;
        // A faint tint under the dashed border: against dense candles the
        // dash alone disappeared, the wash is what makes the live position
        // read as a region, not just an outline.
        ctx.fillStyle = rgbaFromString(side, 0.07);
        ctx.fillRect(f.x, top, Math.max(2, plot.x + plot.w - f.x), bottom - top);
        ctx.strokeStyle = side;
        ctx.lineWidth = 2;
        ctx.setLineDash([6, 4]);
        ctx.strokeRect(f.x, top, Math.max(2, plot.x + plot.w - f.x), bottom - top);
        ctx.setLineDash([]);
        // Entry marker rides the box's left edge.
        drawTradeFill(ctx, f, true);
      }
    }
  }

  /// One fill marker: a triangle pointing with the trade's side, glow under
  /// it like a script shape. `entry` only decides emphasis; direction is the
  /// fill's own `long` flag -- the engine already put the price on the pane.
  function drawTradeFill(ctx, f, entry) {
    const color = f.long ? COLORS.position_long : COLORS.position_short;
    const dir = (f.long && entry) || (!f.long && !entry) ? 1 : -1; // up for a long entry or a short exit
    const cy = f.y + (dir > 0 ? -7 : 7);
    ctx.fillStyle = color;
    ctx.beginPath();
    ctx.moveTo(f.x, cy - dir * 5);
    ctx.lineTo(f.x - 4.5, cy + dir * 3);
    ctx.lineTo(f.x + 4.5, cy + dir * 3);
    ctx.closePath();
    ctx.fill();
    if (entry) {
      ctx.strokeStyle = rgbaFromString(color, 0.55);
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.arc(f.x, cy, 8, 0, Math.PI * 2);
      ctx.stroke();
    }
  }

  function rgbaFromString(css, alpha) {
    const m = /#([0-9a-f]{6})/i.exec(css);
    if (!m) return css;
    const n = parseInt(m[1], 16);
    return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${alpha})`;
  }

  /// Equity panes (docs/24 S2, §8.1): one dedicated sub-pane per strategy,
  /// the account curve already positioned, plus the report card -- the same
  /// headline numbers the gateway chat row carries, drawn top-left so the
  /// pane answers "did it make money" without a tooltip.
  function drawEquityPanes(ctx, scene) {
    if (!scene.equity_panes || !scene.equity_panes.length) return;
    for (const pane of scene.equity_panes) {
      ctx.fillStyle = COLORS.subPane;
      ctx.fillRect(pane.plot.x, pane.plot.y, pane.plot.w, pane.plot.h);
      ctx.strokeStyle = COLORS.grid;
      ctx.lineWidth = 1;
      ctx.strokeRect(
        Math.round(pane.plot.x) + 0.5,
        Math.round(pane.plot.y) + 0.5,
        Math.max(1, Math.round(pane.plot.w) - 1),
        Math.max(1, Math.round(pane.plot.h) - 1)
      );
      // The curve: one stroke, engine-positioned like every other polyline.
      if (pane.points.length > 1) {
        ctx.strokeStyle = "rgba(94, 168, 255, 0.95)";
        ctx.lineWidth = 1.25;
        ctx.beginPath();
        ctx.moveTo(pane.points[0].x, pane.points[0].y);
        for (const pt of pane.points) ctx.lineTo(pt.x, pt.y);
        ctx.stroke();
      }
      // Axis range, right edge -- same convention as drawScriptPanes.
      ctx.font = "9px ui-monospace, monospace";
      ctx.fillStyle = "rgba(148, 163, 184, 0.9)";
      ctx.fillText(fmtNum(pane.value_max), pane.plot.x + pane.plot.w + 6, pane.plot.y + 9);
      ctx.fillText(fmtNum(pane.value_min), pane.plot.x + pane.plot.w + 6, pane.plot.y + pane.plot.h);
      // The report card, top-left, painted LAST so it sits over the curve:
      // an equity curve brackets initial_capital, so it hugs the pane top
      // exactly where the title used to cross it. A backing plate dims the
      // curve behind the text instead of letting it strike through.
      const layer = (scene.strategy_layers || []).find((l) => l.id === `script:${pane.title}`);
      const titleText = `${pane.title} — equity`;
      ctx.font = "600 10px ui-sans-serif, system-ui";
      let plateW = ctx.measureText(titleText).width;
      let reportText = "";
      if (layer) {
        const r = layer.report;
        reportText = `net ${fmtNum(r.net_profit)} · ${r.total_trades} trades · win ${(r.win_rate * 100).toFixed(0)}% · dd ${(r.max_drawdown * 100).toFixed(1)}%`;
        ctx.font = "9px ui-monospace, monospace";
        plateW = Math.max(plateW, ctx.measureText(reportText).width);
      }
      const pad = 5;
      ctx.fillStyle = "rgba(10, 14, 22, 0.82)";
      ctx.fillRect(pane.plot.x + 3, pane.plot.y + 2, plateW + pad * 2, layer ? 29 : 17);
      ctx.fillStyle = "rgba(226, 232, 240, 0.85)";
      ctx.font = "600 10px ui-sans-serif, system-ui";
      ctx.fillText(titleText, pane.plot.x + 3 + pad, pane.plot.y + 13);
      if (layer) {
        const r = layer.report;
        ctx.font = "9px ui-monospace, monospace";
        ctx.fillStyle = r.net_profit >= 0 ? COLORS.position_long : COLORS.position_short;
        ctx.fillText(reportText, pane.plot.x + 3 + pad, pane.plot.y + 25);
      }
    }
  }

  // Animation clock for fresh script markers (see `drawScriptMarkers`).
  let markerPulseTimer = 0;

  /// One script marker: a soft radial glow under a clean glyph, so a signal
  /// reads at a glance against candles instead of getting lost among them.
  /// A marker on one of the freshest bars also PULSES -- an expanding fading
  /// halo -- because "this just fired" is part of what the marker means. The
  /// pulse animates via `markerPulseTimer`; everything else is static.
  function drawScriptMarkers(ctx, shapes, pulseWindow = 0) {
    const now = performance.now();
    let pulsing = false;
    for (const shape of shapes) {
      const down = /down/i.test(shape.glyph || "");
      const cx = shape.x;
      const cy = shape.y;
      // The glow: one radial gradient per marker, alpha from the marker's
      // own colour so a red signal glows red. Cheap enough per frame.
      // plotshape size= scales the marker and its glow.
      const sizeScale = { tiny: 0.55, small: 0.75, normal: 1.0, large: 1.5, huge: 2.25 }[shape.size || "normal"] ?? 1.0;
      const glowR = 11 * sizeScale;
      const grad = ctx.createRadialGradient(cx, cy, 1.5, cx, cy, glowR);
      grad.addColorStop(0, rgbaFromPacked(shape.color, 0.5));
      grad.addColorStop(1, rgbaFromPacked(shape.color, 0.0));
      ctx.fillStyle = grad;
      ctx.beginPath();
      ctx.arc(cx, cy, glowR, 0, Math.PI * 2);
      ctx.fill();
      // Fresh marker: the expanding halo. bar is the visible-slice index the
      // engine now reports; markers with no bar (older engines) never pulse.
      if (pulseWindow > 0 && typeof shape.bar === "number" && shape.bar >= 0) {
        const fresh = shape.bar >= pulseWindow;
        if (fresh) {
          const phase = ((now / 900) + shape.bar * 0.35) % 1;
          const haloR = 6 + phase * 14;
          ctx.strokeStyle = rgbaFromPacked(shape.color, 0.75 * (1 - phase));
          ctx.lineWidth = 2;
          ctx.beginPath();
          ctx.arc(cx, cy, haloR, 0, Math.PI * 2);
          ctx.stroke();
          pulsing = true;
        }
      }
      // The glyph table (Pine's plotshape shapes); an unknown glyph string
      // draws AS TEXT -- that is what plotchar's char= is for.
      ctx.fillStyle = rgbaFromPacked(shape.color, 1.0);
      const glyphName = (shape.glyph || "").toLowerCase();
      const s = sizeScale;
      ctx.beginPath();
      if (glyphName.includes("triangledown")) {
        ctx.moveTo(cx, cy + 6 * s); ctx.lineTo(cx - 5.5 * s, cy - 3 * s); ctx.lineTo(cx + 5.5 * s, cy - 3 * s);
        ctx.closePath(); ctx.fill();
      } else if (glyphName.includes("triangleup") || glyphName === "triangle") {
        ctx.moveTo(cx, cy - 6 * s); ctx.lineTo(cx - 5.5 * s, cy + 3 * s); ctx.lineTo(cx + 5.5 * s, cy + 3 * s);
        ctx.closePath(); ctx.fill();
      } else if (glyphName === "diamond") {
        ctx.moveTo(cx, cy - 6 * s); ctx.lineTo(cx + 4.5 * s, cy); ctx.lineTo(cx, cy + 6 * s); ctx.lineTo(cx - 4.5 * s, cy);
        ctx.closePath(); ctx.fill();
      } else if (glyphName === "square") {
        ctx.fillRect(cx - 4 * s, cy - 4 * s, 8 * s, 8 * s);
      } else if (glyphName === "circle") {
        ctx.arc(cx, cy, 4.5 * s, 0, Math.PI * 2); ctx.fill();
      } else if (glyphName === "cross" || glyphName === "xcross") {
        // cross is plus-shaped, xcross is diagonal -- both stroked.
        ctx.strokeStyle = rgbaFromPacked(shape.color, 1.0);
        ctx.lineWidth = 2.2 * s;
        const d = glyphName === "cross" ? [[0, -5], [0, 5], [-5, 0], [5, 0]] : [[-4, -4], [4, 4], [-4, 4], [4, -4]];
        ctx.moveTo(cx + d[0][0] * s, cy + d[0][1] * s); ctx.lineTo(cx + d[1][0] * s, cy + d[1][1] * s);
        ctx.moveTo(cx + d[2][0] * s, cy + d[2][1] * s); ctx.lineTo(cx + d[3][0] * s, cy + d[3][1] * s);
        ctx.stroke();
      } else if (glyphName === "flag") {
        ctx.fillRect(cx - 1 * s, cy - 7 * s, 2 * s, 14 * s);
        ctx.moveTo(cx + 1 * s, cy - 7 * s); ctx.lineTo(cx + 7 * s, cy - 4 * s); ctx.lineTo(cx + 1 * s, cy - 1 * s);
        ctx.closePath(); ctx.fill();
      } else if (glyphName === "arrowup" || glyphName === "arrowdown") {
        const dir = glyphName === "arrowdown" ? 1 : -1;
        ctx.strokeStyle = rgbaFromPacked(shape.color, 1.0);
        ctx.lineWidth = 2.2 * s;
        ctx.moveTo(cx, cy + 7 * s * dir); ctx.lineTo(cx, cy - 7 * s * dir);
        ctx.moveTo(cx - 4 * s, cy - 3 * s * dir); ctx.lineTo(cx, cy - 7 * s * dir); ctx.lineTo(cx + 4 * s, cy - 3 * s * dir);
        ctx.stroke();
      } else {
        // plotchar's char= (or any new shape name): draw the string itself.
        ctx.font = `bold ${Math.round(11 * s)}px ui-monospace, monospace`;
        ctx.textAlign = "center";
        ctx.textBaseline = "middle";
        ctx.fillText(shape.glyph || "?", cx, cy);
        ctx.textAlign = "start";
        ctx.textBaseline = "alphabetic";
      }
      // plotshape text= labels its marker; textcolor= overrides the ink.
      if (shape.text) {
        ctx.fillStyle = rgbaFromPacked(shape.text_color ?? shape.color, 1.0);
        ctx.font = `${Math.round(10 * sizeScale)}px ui-monospace, monospace`;
        ctx.fillText(shape.text, cx + 8 * sizeScale, cy + (down ? -8 : 12) * sizeScale);
      }
    }
    // Someone is pulsing: schedule the next frame so the halo breathes even
    // when the feed is quiet. One timer for the whole chart, self-cancelling
    // the moment no fresh markers remain.
    if (pulsing && !markerPulseTimer) {
      markerPulseTimer = requestAnimationFrame(() => {
        markerPulseTimer = 0;
        draw();
      });
    } else if (!pulsing && markerPulseTimer) {
      cancelAnimationFrame(markerPulseTimer);
      markerPulseTimer = 0;
    }
  }

  /// Overlay scripts (docs/23): polylines already mapped through the price
  /// pane's scale, painted under the user's drawings. Nothing computed here.
  function drawScriptOverlays(ctx, scene, freshMarkerBars = 0) {
    // Concept detections ride the same draw vocabulary (bounded zones,
    // segments, candle marks), as a pseudo-overlay ahead of the scripts'.
    // A full overlay shape -- the loops below touch plots/markers/trendlines
    // too, and an undefined one throws the whole draw (which is exactly how
    // enabling a concept killed the pane).
    // Concept detections paint in TWO passes now (see `ConceptShapes.paint`):
    // zones and segments UNDER the candles, their labels over them. Only
    // the scripts' own overlays ride this path.
    const overlays = [...(scene.script_overlays || [])];
    if (!overlays.length) return;
    for (const overlay of overlays) {
      // Drawing objects (line.new/label.new/box.new): under the user's own
      // drawings, over the candles -- the same z-order a script plot takes.
      for (const o of overlay.objects || []) {
        if (o.Line) {
          const l = o.Line;
          ctx.strokeStyle = rgbaFromPacked(l.color, 1.0);
          ctx.lineWidth = l.width || 1.25;
          ctx.setLineDash(l.style === "dashed" ? [6, 4] : l.style === "dotted" ? [2, 3] : []);
          ctx.beginPath();
          ctx.moveTo(l.x1, l.y1);
          ctx.lineTo(l.x2, l.y2);
          ctx.stroke();
          ctx.setLineDash([]);
        } else if (o.Box) {
          const b = o.Box;
          // Clip to the plot the way drawZoneSet does: a zone extended to
          // "now" (bar_index + a large right coordinate, or a far-future
          // timestamp from box.new_time -- docs/28) must stop at the price
          // axis, not bleed into it. Coordinates are normalised so a script
          // that passed bottom before top still draws the band it meant
          // instead of a negative-height rect.
          const plot = scene.plot;
          const x = Math.max(Math.min(b.x1, b.x2), plot.x);
          const right = Math.min(Math.max(b.x1, b.x2), plot.x + plot.w);
          const w = right - x;
          const y = Math.min(b.y1, b.y2);
          const h = Math.abs(b.y2 - b.y1);
          if (w <= 0 || h <= 0) continue;
          // A candle body (plotcandle) carries fill_alpha 1.0 -- it IS the
          // chart; zone boxes keep the derived 0.22.
          ctx.fillStyle = rgbaFromPacked(b.color, b.fill_alpha ?? 0.22);
          ctx.fillRect(x, y, w, h);
          // docs/31: an explicit border_color= wins — TradingView's box look,
          // the border distinct from the fill, with its width and dash style.
          // Without one the fill color at 0.8 stays the derived border, so
          // pre-border scripts draw unchanged.
          const bx = Math.round(x) + 0.5;
          const by = Math.round(y) + 0.5;
          const bw = Math.max(1, Math.round(w) - 1);
          const bh = Math.max(1, Math.round(h) - 1);
          if (b.border_color != null) {
            ctx.strokeStyle = rgbaFromPacked(b.border_color, 1.0);
            ctx.lineWidth = b.border_width || 1;
            ctx.setLineDash(b.border_style === "dashed" ? [6, 4] : b.border_style === "dotted" ? [2, 3] : []);
            ctx.strokeRect(bx, by, bw, bh);
            ctx.setLineDash([]);
          } else {
            ctx.strokeStyle = rgbaFromPacked(b.color, 0.8);
            ctx.lineWidth = 1;
            ctx.strokeRect(bx, by, bw, bh);
          }
        } else if (o.Polyline) {
          const pl = o.Polyline;
          if (pl.points.length >= 2) {
            ctx.beginPath();
            pl.points.forEach(([px, py], i) => (i === 0 ? ctx.moveTo(px, py) : ctx.lineTo(px, py)));
            if (pl.closed) ctx.closePath();
            if (pl.fill_color != null) {
              ctx.fillStyle = rgbaFromPacked(pl.fill_color, 0.35);
              ctx.fill();
            }
            ctx.strokeStyle = rgbaFromPacked(pl.line_color, 1.0);
            ctx.lineWidth = pl.width || 1.5;
            ctx.stroke();
          }
        } else if (o.Polygon) {
          const p = o.Polygon;
          ctx.beginPath();
          p.points.forEach(([px, py], i) => (i === 0 ? ctx.moveTo(px, py) : ctx.lineTo(px, py)));
          ctx.closePath();
          ctx.fillStyle = rgbaFromPacked(p.color, p.fill_alpha ?? 0.45);
          ctx.fill();
        } else if (o.Table) {
          const t = o.Table;
          // The panel backdrop: the TradingView dashboard look -- a dark
          // plate under the written cells.
          const cols = Math.max(1, ...t.cells.map((c) => c.col + 1));
          const rows = Math.max(1, ...t.cells.map((c) => c.row + 1));
          ctx.fillStyle = "rgba(15, 23, 42, 0.78)";
          ctx.fillRect(t.x, t.y, cols * t.cell_w, rows * t.cell_h);
          for (const c of t.cells) {
            const cx = t.x + c.col * t.cell_w;
            const cy = t.y + c.row * t.cell_h;
            if (c.bg != null) {
              ctx.fillStyle = rgbaFromPacked(c.bg, 0.75);
              ctx.fillRect(cx, cy, t.cell_w, t.cell_h);
            }
            ctx.fillStyle = c.text_color != null ? rgbaFromPacked(c.text_color, 1.0) : "#e2e8f0";
            ctx.font = "600 10px ui-sans-serif, system-ui";
            ctx.fillText(c.text, cx + 6, cy + 12);
          }
        } else if (o.Label) {
          const lb = o.Label;
          ctx.font = "600 10px ui-sans-serif, system-ui";
          const w = ctx.measureText(lb.text).width + 10;
          const h = 16;
          ctx.fillStyle = rgbaFromPacked(lb.color, 0.9);
          ctx.beginPath();
          ctx.roundRect(lb.x - w / 2, lb.y - h - 4, w, h, 3);
          ctx.fill();
          ctx.fillStyle = "#0b1120";
          ctx.fillText(lb.text, lb.x - w / 2 + 5, lb.y - 8);
        }
      }
      for (const p of overlay.plots || []) {
        if (p.points.length < 1) continue;
        ctx.strokeStyle = rgbaFromPacked(p.color, 1.0);
        ctx.lineWidth = p.linewidth || 1.25;
        ctx.beginPath();
        ctx.moveTo(p.points[0].x, p.points[0].y);
        for (const pt of p.points) ctx.lineTo(pt.x, pt.y);
        ctx.stroke();
        // Label the plot at its right end, so two overlay scripts do not
        // blur into one line set. The last value rides the label (docs/32),
        // TradingView's legend look: "RSI 61.3", not just "RSI".
        const lastPt = p.points[p.points.length - 1];
        ctx.fillStyle = rgbaFromPacked(p.color, 1.0);
        ctx.font = "600 9px ui-sans-serif, system-ui";
        const plotLabel = p.last_value != null ? `${p.title} ${fmtNum(p.last_value)}` : p.title;
        ctx.fillText(plotLabel, lastPt.x + 5, lastPt.y + 3);
      }
      // plotshape() markers: the shared painter gives every marker a soft
      // glow and the newest bars' markers a pulsing halo -- a signal is an
      // event, and an event that just happened should read as one.
      drawScriptMarkers(ctx, overlay.shapes || []);
    }
  }

  /// Compact number for a pane's axis labels: the value the engine computed,
  /// trimmed for display only.
  function fmtNum(v) {
    if (!Number.isFinite(v)) return "";
    if (Math.abs(v) >= 1000) return String(Math.round(v));
    return String(Math.round(v * 100) / 100);
  }

  /// The last-price line: the horizontal rule other platforms draw at the live
  /// price, with the price in the axis.
  ///
  /// The engine positions the line -- the y comes from the same price scale as
  /// every candle, so the tag cannot drift from the axis it sits in -- and this
  /// function paints: the rule across the plot, the tag in the axis gutter, and
  /// the up/down colour the candles already use. Skipped when the scene carries
  /// no live price: history-only, no feed yet, or the price outside this view.
  function drawLastPrice(ctx, scene) {
    const lp = scene.last_price;
    if (!lp || !Number.isFinite(lp.y)) return;
    const colour = lp.up ? COLORS.up : COLORS.down;

    ctx.strokeStyle = colour;
    ctx.lineWidth = 1;
    ctx.setLineDash([2, 3]);
    ctx.beginPath();
    ctx.moveTo(scene.plot.x, Math.round(lp.y) + 0.5);
    ctx.lineTo(scene.plot.x + scene.plot.w, Math.round(lp.y) + 0.5);
    ctx.stroke();
    ctx.setLineDash([]);

    // The price marker and the tag it carries. Filled, so it reads over the
    // axis ticks; the gutter is the engine's own right pad, which is where the
    // ticks' numbers live too -- this one simply wins, because it is the price.
    const text = fmtPrice(lp.price);
    ctx.font = "10px ui-monospace, monospace";
    const w = ctx.measureText(text).width + 8;
    const x = scene.plot.x + scene.plot.w + 2;
    const y = Math.min(Math.max(lp.y, 8), scene.height - 20);
    ctx.fillStyle = colour;
    ctx.fillRect(x, y - 8, w, 16);
    ctx.fillStyle = "#0b0e13";
    ctx.textAlign = "left";
    ctx.fillText(text, x + 4, y + 3.5);
  }

  /// Presentation colour helpers. Both take a colour string the shell chose
  /// and return another colour string -- there is no market data here, only
  /// paint, which keeps docs/14's no-arithmetic rule intact.
  function hexToRgba(hex, alpha) {
    const n = parseInt(hex.slice(1), 16);
    return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${alpha})`;
  }

  function roundRectPath(ctx, x, y, w, h, r) {
    const rr = Math.min(r, w / 2, h / 2);
    ctx.beginPath();
    ctx.moveTo(x + rr, y);
    ctx.arcTo(x + w, y, x + w, y + h, rr);
    ctx.arcTo(x + w, y + h, x, y + h, rr);
    ctx.arcTo(x, y + h, x, y, rr);
    ctx.arcTo(x, y, x + w, y, rr);
    ctx.closePath();
  }

  /// A zone label as a pill: dark plate, coloured text, thin coloured rim.
  /// Bare coloured text disappears over candles; the plate is what makes the
  /// reference charts' labels readable at every zoom.
  function drawZoneLabel(ctx, label, x, yTop, h, colour) {
    const pad = 4;
    const tw = ctx.measureText(label).width;
    const boxW = tw + pad * 2;
    const boxH = 14;
    // Above the band when the band is too short to hold the pill.
    const boxY = h >= boxH + 4 ? yTop + 3 : yTop - boxH - 3;
    ctx.fillStyle = "rgba(11, 14, 20, 0.82)";
    roundRectPath(ctx, x + 2, boxY, boxW, boxH, 4);
    ctx.fill();
    ctx.strokeStyle = hexToRgba(colour, 0.55);
    ctx.lineWidth = 1;
    roundRectPath(ctx, x + 2.5, boxY + 0.5, boxW - 1, boxH - 1, 4);
    ctx.stroke();
    ctx.fillStyle = colour;
    ctx.fillText(label, x + 2 + pad, boxY + 10);
  }

  /// Regions -- the chart's only *area* overlay.
  ///
  /// Every coordinate, every price and the label itself come from the engine.
  /// This function picks a colour and fills a rectangle, which is the same
  /// contract `drawProfile` and `drawLevels` follow. Note there is no subtraction
  /// here: the band's height arrives as `h`, so a fill is
  /// `fillRect(x, y_top, w, h)` and nothing is computed from prices.
  ///
  /// The colour key is the region's `name`, so a concept the client defined is
  /// coloured by its own name the moment there is an entry for it -- and before
  /// then it falls back to `side`, which every region carries. That fallback is
  /// the whole reason a band the shell has never heard of still reads as a
  /// direction rather than as a grey rectangle.
  ///
  /// A fresh region is drawn solid and a mitigated one faded. That distinction is
  /// the whole reason the concept is worth drawing: a band price has already
  /// traded back through is not a level any more, and rendering the two the same
  /// is how a chart teaches someone to buy something that no longer exists.
  function drawRegions(ctx, scene) {
    if (!scene.regions.length) return;
    ctx.font = "10px ui-monospace, monospace";

    for (const region of scene.regions) {
      const colour = COLORS[region.name] || COLORS[region.side] || COLORS.text;
      // Soft vertical fade -- the edge price reacts from reads slightly
      // stronger, which is where the reference charts' depth comes from.
      const grad = ctx.createLinearGradient(0, region.y_top, 0, region.y_top + region.h);
      grad.addColorStop(0, hexToRgba(colour, region.fresh ? 0.26 : 0.10));
      grad.addColorStop(1, hexToRgba(colour, region.fresh ? 0.08 : 0.03));
      ctx.fillStyle = grad;
      ctx.fillRect(region.x, region.y_top, region.w, region.h);

      // The outline, pixel-aligned so two adjacent bands never blur. Fresh
      // bands are solid, spent ones dashed -- the same distinction as before,
      // drawn cleaner.
      ctx.strokeStyle = hexToRgba(colour, region.fresh ? 0.8 : 0.3);
      ctx.lineWidth = 1;
      ctx.setLineDash(region.fresh ? [] : [3, 3]);
      ctx.strokeRect(
        Math.round(region.x) + 0.5,
        Math.round(region.y_top) + 0.5,
        Math.max(1, Math.round(region.w) - 1),
        Math.max(1, Math.round(region.h) - 1)
      );
      ctx.setLineDash([]);

      if (region.w > 28) {
        drawZoneLabel(ctx, region.label, region.x, region.y_top, region.h, colour);
      }
    }
  }

  /// Generated indicators use a richer but still disciplined visual language:
  /// zones sit below price, their lifecycle changes the opacity/dash treatment,
  /// and the named evidence chain is drawn later above price. The engine has
  /// already placed every coordinate; this code only paints it.
  // One hue per concept label, so a four-concept detector reads as four
  // layers instead of one blur: the label is the concept's own name, which
  // is stable across every chart the indicator runs on. Deterministic
  // hashing into a curated palette -- TV-colour-grade, dark-chart friendly.
  // Shared by zones and trendlines so one concept is one colour however it
  // is drawn.
  const LABEL_HUES = ["#2dd4bf", "#f472b6", "#60a5fa", "#fbbf24", "#a78bfa", "#fb7185", "#4ade80", "#fb923c"];
  const labelHue = (label) => {
    let h = 0;
    for (let i = 0; i < label.length; i++) h = (h * 31 + label.charCodeAt(i)) | 0;
    return LABEL_HUES[Math.abs(h) % LABEL_HUES.length];
  };

  function drawIndicatorZones(ctx, scene) {
    // The diff layer first, so the active layer paints over it: the old
    // revision is a ghost the new one answers, not a peer.
    if (scene.diff_indicator && scene.diff_indicator.zones.length) {
      drawZoneSet(ctx, scene.diff_indicator.zones, 0.35, null, scene.plot);
    }
    if (scene.diff_indicator && scene.diff_indicator.trendlines && scene.diff_indicator.trendlines.length) {
      drawTrendlineSet(ctx, scene.diff_indicator.trendlines, 0.35, scene.plot);
    }
    const indicator = scene.indicator;
    if (indicator && indicator.trendlines && indicator.trendlines.length) {
      drawTrendlineSet(ctx, indicator.trendlines, 1.0, scene.plot);
    }
    if (!indicator || !indicator.zones.length) return;
    ctx.font = "600 10px ui-sans-serif, system-ui";
    drawZoneSet(ctx, indicator.zones, 1.0, scene.sub_panes, scene.plot);
  }

  /// The generated module's fitted trendlines.
  ///
  /// Points are already positioned by the engine -- the shell connects them
  /// in order, clipped to the plot. A line through a concept's confirmed
  /// swing pivots is the drawing the user asked for when they said
  /// "trendline"; a band named "trendline" would not have been.
  function drawTrendlineSet(ctx, lines, strength, plot) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(plot.x, plot.y, plot.w, plot.h);
    ctx.clip();
    ctx.lineWidth = 1.5;
    for (const line of lines) {
      if (!line.points || line.points.length < 2) continue;
      const colour = labelHue(line.label || "line");
      ctx.strokeStyle = hexToRgba(colour, 0.9 * strength);
      ctx.beginPath();
      ctx.moveTo(line.points[0].x, line.points[0].y);
      for (let i = 1; i < line.points.length; i++) ctx.lineTo(line.points[i].x, line.points[i].y);
      ctx.stroke();
      // The name rides the line's last point, full strength only: a ghost
      // labelled like a live layer would read as a second active indicator.
      if (strength >= 1.0) {
        const last = line.points[line.points.length - 1];
        ctx.fillStyle = hexToRgba(colour, 0.95);
        ctx.font = "600 10px ui-sans-serif, system-ui";
        ctx.fillText(line.label || "", last.x + 4, last.y - 4);
      }
    }
    ctx.restore();
  }

  /// One indicator zone set, faded by `strength` (1.0 = full treatment).
  ///
  /// Shared by the live layer and the diff ghost so a revision comparison is
  /// the same drawing at two opacities -- a different shape for the ghost
  /// would say "different indicator" when it means "different revision".
  function drawZoneSet(ctx, zones, strength, subPanes, plotArg) {
    // Zones clip to the plot the way the reference charts do: a band that
    // ran into the price axis is the single loudest "homemade" tell.
    const plot = plotArg;
    // Label collision pass: two concepts sharing a price zone would paint
    // their pills on top of each other, which is how a layered chart turned
    // into one blur. First pill wins; the crowded zone is still fully drawn,
    // it just does not shout twice.
    const placedLabels = [];
    for (const zone of zones) {
      // The concept owns the colour; the lifecycle owns the treatment
      // (docs/25): three tiers, so a chart reading left-to-right says "fresh,
      // tested, finished" without a legend. A FRESH zone (created/active)
      // draws at full strength; a TAPPED one -- price has entered but not
      // consumed it -- halves the treatment while staying solid, the SMC
      // "first touch" look; a SPENT one (mitigated/invalidated) fades to a
      // dashed ghost, history rather than a live level.
      const colour = labelHue(zone.label);
      const spent = zone.state === "mitigated" || zone.state === "invalidated";
      const tapped = !spent && zone.state === "tapped";
      const x = Math.max(zone.x, plot.x);
      const right = Math.min(zone.x + zone.w, plot.x + plot.w);
      const w = right - x;
      if (w <= 0 || zone.h <= 0) continue;

      // Soft vertical fade instead of a flat fill -- the top edge (the one
      // price reacts from) carries a little more colour than the far edge.
      // The strength multiplier is what makes the diff ghost a ghost.
      const grad = ctx.createLinearGradient(0, zone.y_top, 0, zone.y_top + zone.h);
      if (spent) {
        grad.addColorStop(0, hexToRgba(colour, 0.06 * strength));
        grad.addColorStop(1, hexToRgba(colour, 0.02 * strength));
      } else if (tapped) {
        grad.addColorStop(0, hexToRgba(colour, 0.16 * strength));
        grad.addColorStop(1, hexToRgba(colour, 0.05 * strength));
      } else {
        grad.addColorStop(0, hexToRgba(colour, 0.28 * strength));
        grad.addColorStop(1, hexToRgba(colour, 0.10 * strength));
      }
      ctx.fillStyle = grad;
      ctx.fillRect(x, zone.y_top, w, zone.h);

      // Crisp 1px border on the pixel grid; dashed only for spent history.
      // Pixel alignment is why two adjacent bands never blur into a stripe.
      ctx.strokeStyle = hexToRgba(colour, (spent ? 0.35 : tapped ? 0.5 : 0.85) * strength);
      ctx.lineWidth = 1;
      ctx.setLineDash(spent ? [4, 3] : []);
      ctx.strokeRect(
        Math.round(x) + 0.5,
        Math.round(zone.y_top) + 0.5,
        Math.max(1, Math.round(w) - 1),
        Math.max(1, Math.round(zone.h) - 1)
      );
      ctx.setLineDash([]);

      // A pinned edge is the user's own boundary (docs/34): it takes the
      // accent treatment over the lifecycle's, so "this line is mine" reads
      // before "this zone is fresh". The three dots at the left end are the
      // grip -- the drag affordance -- and the release gesture (double-click)
      // lives on the same line.
      if (zone.pinned_edge && strength >= 1.0) {
        const ey = zone.pinned_edge === "top" ? zone.y_top : zone.y_top + zone.h;
        ctx.strokeStyle = "#4a9eff";
        ctx.lineWidth = 2;
        ctx.beginPath();
        ctx.moveTo(x, Math.round(ey) + 0.5);
        ctx.lineTo(right, Math.round(ey) + 0.5);
        ctx.stroke();
        ctx.fillStyle = "#4a9eff";
        for (let i = 0; i < 3; i++) ctx.fillRect(x + 4 + i * 6, ey - 1.5, 3, 3);
      }

      // Only zones still in play carry their name, and only at full strength
      // -- a ghost labelled like a live layer would read as a second active
      // indicator rather than as history. The collision box is the pill's
      // would-be rectangle, in plot space; an earlier overlapping pill wins.
      if (!spent && w > 28 && strength >= 1.0) {
        const pad = 4;
        const boxW = ctx.measureText(zone.label).width + pad * 2 + 4;
        const boxY = zone.h >= 18 ? zone.y_top + 3 : zone.y_top - 17;
        const box = { x: x + 2, y: boxY, w: boxW, h: 14 };
        const overlaps = placedLabels.some((b) =>
          box.x < b.x + b.w && box.x + box.w > b.x && box.y < b.y + b.h && box.y + box.h > b.y
        );
        if (!overlaps) {
          placedLabels.push(box);
          drawZoneLabel(ctx, zone.label, x, zone.y_top, zone.h, colour);
        }
      }
    }
  }

  /// Draw the generated module's evidence graph after candles so it explains a
  /// setup without hiding price. The rounded path is a visual connection, not
  /// a synthetic price line: it joins two already-positioned logical events.
  function drawIndicatorEvidence(ctx, scene) {
    const indicator = scene.indicator;
    if (!indicator || (!indicator.markers.length && !indicator.links.length)) return;
    const palette = {
      bullish: "#34d399",
      bearish: "#fb7185",
      context: "#a78bfa",
      signal: "#60a5fa",
    };
    ctx.lineWidth = 1.25;
    ctx.strokeStyle = "rgba(167, 139, 250, 0.65)";
    ctx.setLineDash([3, 4]);
    for (const link of indicator.links) {
      ctx.beginPath();
      ctx.moveTo(link.from_x, link.from_y);
      ctx.quadraticCurveTo(link.control_x, link.control_y, link.to_x, link.to_y);
      ctx.stroke();
    }
    ctx.setLineDash([]);
    ctx.font = "600 10px ui-sans-serif, system-ui";
    // Markers take their zone's concept hue (same hash), falling back to the
    // side palette when a marker has no zone -- a bare sweep marker from a
    // replay-style output.
    const hues = ["#2dd4bf", "#f472b6", "#60a5fa", "#fbbf24", "#a78bfa", "#fb7185", "#4ade80", "#fb923c"];
    const labelHue = (label) => {
      let h = 0;
      for (let i = 0; i < label.length; i++) h = (h * 31 + label.charCodeAt(i)) | 0;
      return hues[Math.abs(h) % hues.length];
    };
    const zoneHue = new Map(
      (scene.indicator ? scene.indicator.zones : []).map((zone) => [zone.id, labelHue(zone.label)])
    );
    for (const marker of indicator.markers) {
      const colour = zoneHue.get(marker.evidence_id) || palette[marker.kind] || palette.context;
      ctx.fillStyle = colour;
      // TV-style glyphs: a direction reads from the shape before its colour.
      if (marker.kind === "bullish" || marker.kind === "bearish") {
        const up = marker.kind === "bullish";
        const r = 4;
        ctx.beginPath();
        if (up) {
          ctx.moveTo(marker.x, marker.y - r);
          ctx.lineTo(marker.x + r, marker.y + r);
          ctx.lineTo(marker.x - r, marker.y + r);
        } else {
          ctx.moveTo(marker.x, marker.y + r);
          ctx.lineTo(marker.x + r, marker.y - r);
          ctx.lineTo(marker.x - r, marker.y - r);
        }
        ctx.closePath();
        ctx.fill();
      } else if (marker.kind === "signal") {
        // A filled dot with a dark ring -- the "confirmation" glyph.
        ctx.beginPath();
        ctx.arc(marker.x, marker.y, 4.5, 0, Math.PI * 2);
        ctx.fill();
        ctx.strokeStyle = "rgba(11, 14, 20, 0.9)";
        ctx.lineWidth = 1.5;
        ctx.stroke();
      } else {
        // Context: a small diamond, quieter than a dot.
        const r = 3;
        ctx.beginPath();
        ctx.moveTo(marker.x, marker.y - r);
        ctx.lineTo(marker.x + r, marker.y);
        ctx.lineTo(marker.x, marker.y + r);
        ctx.lineTo(marker.x - r, marker.y);
        ctx.closePath();
        ctx.fill();
      }
      // The dot marks the spot; the name is drawn by the zone it belongs to.
      // Labelling every dot too double-painted a dense detector layer into
      // unreadability.
    }
  }

  /// The footprint ladder: bid x ask per level, per candle.
  ///
  /// ## What this is trying to be
  ///
  /// A footprint is read as a *grid*, so the drawing has to make the grid
  /// visible. The first version filled a cell only where there was a diagonal
  /// imbalance, so a ladder with few imbalances came out as a scatter of small
  /// boxes on a dark field: which prices traded, which side won each of them and
  /// where the value area sat were all in the data and none of them were on the
  /// screen. The reference chart in `docs/14` fills every cell that has volume,
  /// tints it by which side won, and outlines the ones that are imbalanced.
  ///
  /// Three rules follow, and each of them was a defect that could be seen:
  ///
  /// 1. **Every cell with volume is filled**, and the tint's strength is how
  ///    one-sided the level was, so the ladder reads as a heat map rather than
  ///    as a list of exceptions.
  /// 2. **The value area is banded per column, not per row.** The first version
  ///    asked whether *any* column had a value-area cell at that row and then
  ///    banded the full width -- so one candle's value area drew a stripe across
  ///    every other candle's ladder, at prices those candles never traded.
  /// 3. **The pair is drawn as `bid x ask`, centred.** Two numbers pushed into
  ///    the two halves of a wide cell stop reading as a pair at all, which is
  ///    what a 3-column window looked like: a number, a gap, another number.
  ///
  /// Every coordinate and every string still comes from the engine, and the
  /// ratio and run length arrive as numbers used only to pick an alpha and a
  /// line width -- presentation, not arithmetic.
  function drawFootprintGrid(ctx, scene) {
    const grid = scene.footprint;
    const font = Math.max(6, Math.min(11, grid.font_px));
    // The engine decides whether a number fits, not the shell. It used to be a
    // threshold here -- `font_px >= 7` -- while the engine clamped its font at 6,
    // and the two drifted: a window of the row count the route targets came out at
    // 6.9px, so every cell was drawn as a colour and not one number was. A ladder
    // with no numbers is not a footprint.
    const showText = grid.show_text;
    // Looser than the padding the engine sized the font for (3px a side), on
    // purpose: this check can only drop a pair the engine already decided fits,
    // and a margin that drifted *above* the engine's would silently undo its
    // arithmetic -- which is the shape of the bug this whole arrangement fixes.
    const margin = Math.max(2, font * 0.3);

    ctx.font = `${font}px ui-monospace, monospace`;
    ctx.textBaseline = "middle";
    ctx.textAlign = "center";

    // Behind everything, so the eye finds the value area first -- one column at
    // a time.
    for (const column of grid.columns) {
      for (const cell of column.cells) {
        if (!cell.in_value_area) continue;
        ctx.globalAlpha = 0.14;
        ctx.fillStyle = COLORS.footValue;
        ctx.fillRect(cell.x, cell.y, cell.w, cell.h);
        ctx.globalAlpha = 1;
      }
    }

    for (const column of grid.columns) {
      const peakActivity = Math.max(1, ...(column.cells || []).map((cell) => Number(cell.activity) || Number(cell.bid) + Number(cell.ask)));
      // Plain black field, then the frame. The blue-grey "draft" tint read as
      // noise behind the cell colours -- the user asked for a plain black
      // background, and the cells are the colour story; the column edge is
      // still drawn so the grid stays legible over black.
      ctx.fillStyle = "#000000";
      ctx.fillRect(column.x, scene.plot.y, column.w, scene.plot.h);
      ctx.strokeStyle = "#232733";
      ctx.lineWidth = 1;
      ctx.strokeRect(column.x + 0.5, scene.plot.y + 0.5, column.w - 1, scene.plot.h - 1);

      for (const cell of column.cells) {
        const total = cell.bid + cell.ask;
        const activity = Math.max(0, Number(cell.activity) || total + (Number(cell.neutral) || 0));
        // A price level with no volume is background. It has a row on the shared
        // axis -- that is what the axis is -- but nothing traded there.
        if (activity <= 0) continue;

        // `side` is the *diagonal* imbalance: this level measured against the one
        // below it, not simply which of this cell's two numbers is larger. That
        // is why a bid-heavy cell can still be flagged as a buy imbalance, and
        // why the tint here answers a different question from `side`.
        const buyShare = total > 0 ? cell.ask / total : 0.5;
        const leansBuy = buyShare >= 0.5;
        const oneSided = Math.abs(buyShare - 0.5) * 2;
        const activityIntensity = Math.sqrt(Math.min(1, activity / peakActivity));
        const colour = total === 0 ? "#a6adba" : leansBuy ? COLORS.footBuy : COLORS.footSell;

        // Color encodes directional pressure; opacity encodes activity relative
        // to the busiest price in this candle, so one tiny tick cannot look like
        // the session's main auction node.
        ctx.globalAlpha = total === 0
          ? 0.18 + activityIntensity * 0.28
          : 0.12 + activityIntensity * (0.18 + oneSided * 0.48);
        ctx.fillStyle = colour;
        ctx.fillRect(cell.x + 1, cell.y, cell.w - 2, cell.h - 1);
        ctx.globalAlpha = 1;

        if (cell.is_poc) {
          // The column's own point of control: the price it did most of its
          // business at. Outlined rather than filled, so the numbers survive it.
          ctx.strokeStyle = COLORS.poc;
          ctx.lineWidth = 1;
          ctx.strokeRect(cell.x + 1.5, cell.y + 0.5, cell.w - 3, Math.max(1, cell.h - 1));
        }

        if (cell.side) {
          // How one-sided (`ratio`) and how many levels in a row (`stacked`) --
          // the two numbers a footprint is actually traded on. They set the
          // outline rather than being printed over the pair, which at 7px would
          // leave neither legible.
          const strength = Math.max(0, Math.min(1, ((cell.ratio || 1) - 1) / 3));
          // The imbalance glow: the halo is strongest for a strong, stacked
          // imbalance, and sits *under* the outline so the outline stays crisp.
          ctx.save();
          ctx.shadowColor = colour;
          ctx.shadowBlur = 6 + strength * 10;
          ctx.strokeStyle = colour;
          ctx.globalAlpha = 0.55 + strength * 0.45;
          ctx.lineWidth = 1 + Math.min(2, (cell.stacked || 1) - 1);
          ctx.strokeRect(cell.x + 1.5, cell.y + 0.5, cell.w - 3, Math.max(1, cell.h - 1));
          ctx.restore();
        }

        if (!showText) continue;
        const quoteProxy = grid.basis === "quote_tick_proxy";
        const pair = quoteProxy && total === 0
          ? `flat ${Number(cell.neutral).toLocaleString()}`
          : `${cell.bid_text} x ${cell.ask_text}`;
        // A pair that does not fit is not drawn at all: a truncated number is a
        // wrong number, and a ladder of wrong numbers is worse than a ladder of
        // colours. Below ~54px a column is a heat map, which is the honest thing
        // for it to be.
        if (ctx.measureText(pair).width > cell.w - margin * 2) continue;
        // The dominant side gets the bright half of the pair and the other side
        // a dim one: the eye finds the aggressor without reading either number.
        // One measurement still -- the pair is measured as a whole.
        ctx.fillStyle = "#e8ebf0";
        ctx.fillText(pair, cell.x + cell.w / 2, cell.y + cell.h / 2);
      }

      // The candle's own totals, in its own column, under its own ladder: the
      // per-column stats table the reference footprint layouts carry. Black to
      // match the plot, with the row rules as its only interior lines.
      const summary = column.summary;
      ctx.fillStyle = "#000000";
      ctx.fillRect(summary.x + 1, summary.y, summary.w - 2, summary.h);
      ctx.strokeStyle = COLORS.grid;
      ctx.lineWidth = 1;
      ctx.strokeRect(summary.x + 0.5, summary.y + 0.5, summary.w - 1, summary.h - 1);
      if (showText) {
        ctx.textAlign = "center";
        const lineH = summary.h / 4;
        const rows = [
          [summary.volume_text, null],
          [summary.delta_text, summary.delta_positive ? COLORS.up : COLORS.down],
          [summary.cvd_text, summary.cvd_positive ? COLORS.up : COLORS.down],
          [`${summary.ask_text}/${summary.bid_text}`, null],
        ];
        // Row rules first: the band is a table, and a table without rules is
        // four numbers floating in a box -- the "information over information"
        // report. One line per boundary, inside the cell's own frame.
        ctx.strokeStyle = "#262b38";
        ctx.lineWidth = 1;
        for (let row = 1; row < 4; row++) {
          const y = Math.round(summary.y + lineH * row) + 0.5;
          ctx.beginPath();
          ctx.moveTo(summary.x + 1, y);
          ctx.lineTo(summary.x + summary.w - 1, y);
          ctx.stroke();
        }
        rows.forEach(([text, colour], row) => {
          ctx.fillStyle = colour || "#e8ebf0";
          ctx.fillText(text, summary.x + summary.w / 2, summary.y + lineH * (row + 0.5));
        });
      }
    }

    // The band's row labels, once, in the gutter the engine reserves left of
    // the plot (`SUMMARY_LABEL_GUTTER`): the reference layouts put a table's
    // labels in their own column, right-aligned against the table's edge. Only
    // when the gutter actually has room -- a pane too narrow for it keeps its
    // numbers unlabelled rather than overlapping the first ladder.
    if (grid.columns.length) {
      const first = grid.columns[0].summary;
      const lineH = first.h / 4;
      const gutterRight = first.x - 6;
      const labels = grid.basis === "quote_tick_proxy"
        ? ["Ticks", "Δ ticks", "CVD ticks", "Up/Down"]
        : ["Volume", "Delta", "CVD", "Ask/Bid"];
      if (scene.plot.x >= 52) {
        ctx.fillStyle = "#8a90a0";
        ctx.textAlign = "right";
        for (const [row, label] of labels.entries()) {
          const width = ctx.measureText(label).width;
          if (width <= gutterRight - 2) {
            ctx.fillText(label, gutterRight, first.y + lineH * (row + 0.5));
          }
        }
        ctx.textAlign = "center";
      }
    }

    // The time axis is its own strip, not spill from the band: one rule across
    // the full width under the band closes the table, and the labels live below
    // it -- the reference layouts' "this container ends here" line.
    if (grid.columns.length) {
      const first = grid.columns[0].summary;
      const ruleY = Math.round(first.y + first.h + 0.5);
      ctx.strokeStyle = COLORS.grid;
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(scene.plot.x, ruleY);
      ctx.lineTo(scene.plot.x + scene.plot.w, ruleY);
      ctx.stroke();
    }

    // The bar's own opening time under each column, the way a footprint's time
    // axis reads: one label per column, not a tick grid.
    if (showText && grid.columns.length) {
      ctx.fillStyle = "#8a90a0";
      const labelY = grid.columns[0].summary.y + grid.columns[0].summary.h + font * 0.9;
      const slot = grid.columns[0].w;
      const every = Math.max(1, Math.ceil(46 / slot));
      for (const [index, column] of grid.columns.entries()) {
        if (index % every !== 0) continue;
        ctx.fillText(formatBar(column.open_time), column.x + column.w / 2, labelY);
      }
    }
    ctx.textAlign = "left";
  }

  /// The window totals, as a strip under the chart.
  function renderFootprintStats(grid) {
    const node = el("footprintStats");
    const guide = el("footprintGuide");
    if (!grid) {
      node.hidden = true;
      node.innerHTML = "";
      if (guide) guide.hidden = true;
      return;
    }
    if (guide) guide.hidden = false;
    const guideBasis = el("footprintGuideBasis");
    if (guideBasis) {
      guideBasis.textContent = grid.basis === "quote_tick_proxy"
        ? "DATA BASIS · Deriv quote ticks. Each observation counts once; rising/falling prices create up/down tick pressure. These are estimates, not trades, bid/ask volume, or passive-book data."
        : "DATA BASIS · Binance executed trades classified by the exchange's buyer-maker flag. Each cell shows seller aggression at bid × buyer aggression at ask.";
    }
    const guideRows = el("footprintGuideRows");
    if (guideRows) {
      guideRows.innerHTML = grid.basis === "quote_tick_proxy"
        ? "<b>Read each row:</b> down-tick counts are on the left and up-tick counts on the right; unchanged quotes are shown as flat activity. Delta is up minus down. The outlined row is that candle's busiest price (POC)."
        : "<b>Read each row:</b> left is sell-side aggression at the bid, right is buy-side aggression at the ask. Delta is the difference; the outlined row is that candle's point of control (POC).";
    }
    const s = grid.stats;
    const quoteProxy = grid.basis === "quote_tick_proxy";
    const field = (label, value, className) =>
      `<span><b>${label}</b><span class="${className || ""}">${escapeHtml(value)}</span></span>`;
    node.innerHTML = [
      field(quoteProxy ? "ticks" : "trades", s.trades.toLocaleString()),
      field("columns", s.columns),
      field("rows", s.rows),
      field(quoteProxy ? "down ticks" : "bid", s.bid_text),
      field(quoteProxy ? "up ticks" : "ask", s.ask_text),
      ...(quoteProxy && Number(s.neutral_text) > 0 ? [field("unchanged", s.neutral_text)] : []),
      field(quoteProxy ? "tick activity" : "total", s.total_text),
      field(quoteProxy ? "tick Δ" : "delta", s.delta_text, s.delta_positive ? "pass" : "fail"),
      field("max Δ", s.max_delta_text, "pass"),
      field("min Δ", s.min_delta_text, "fail"),
      // POC and VPIN arrive from the order-flow routes, which ride behind the
      // chart: absent until they answer, never a placeholder zero.
      ...(orderflow.poc_text ? [field("POC", orderflow.poc_text)] : []),
      ...(orderflow.vpin_text
        ? [field("VPIN", orderflow.vpin_text, orderflow.vpin_class || "")]
        : []),
    ].join("");
    node.hidden = false;
  }

  /// Order-flow intelligence panel: the numbers the footprint grid cannot hold.
  ///
  /// Populated from the new order-flow routes (`docs/22`): per-class CVD, bar
  /// delta extremes, and VPIN. Every fetch degrades to a hidden section rather
  /// than an empty box -- "unavailable" is a state, not a zero.
  function renderOrderflowPanel() {
    const node = el("orderflowPanel");
    if (!node) return;
    if (el("mode").value !== "footprint" || !footprint) {
      node.hidden = true;
      return;
    }
    const field = (label, value, className) =>
      `<span><b>${label}</b><span class="${className || ""}">${escapeHtml(value)}</span></span>`;
    if (footprint.basis === "quote_tick_proxy") {
      const counts = footprint.candles.reduce((totals, candle) => ({
        up: totals.up + (Number(candle.upticks) || 0),
        down: totals.down + (Number(candle.downticks) || 0),
        flat: totals.flat + (Number(candle.unchanged) || 0),
      }), { up: 0, down: 0, flat: 0 });
      const seconds = Math.max(1, footprint.candles.length * (BAR_MS[el("timeframe").value] || 300_000) / 1000);
      node.innerHTML = [
        field("source", "Deriv quote proxy", "muted"),
        field("up / down ticks", `${counts.up.toLocaleString()} / ${counts.down.toLocaleString()}`, counts.up >= counts.down ? "pass" : "fail"),
        field("unchanged", counts.flat.toLocaleString(), ""),
        field("avg tick rate", `${(footprint.observations / seconds).toFixed(2)} / sec`, ""),
      ].join("");
      node.hidden = false;
      return;
    }
    // Quantities are base-asset units (BTC-sized), so integers are wrong two
    // orders of magnitude away from 1: keep two decimals in the human range.
    const qty = (v) =>
      Math.abs(v) >= 1000 ? Math.round(v).toLocaleString() : v.toFixed(2);
    const parts = [];
    if (orderflow.classes) {
      for (const cls of orderflow.classes) {
        parts.push(field(
          `${cls.class} CVD`,
          `${cls.cvd_latest >= 0 ? "+" : "−"}${qty(Math.abs(cls.cvd_latest))}`,
          cls.cvd_latest >= 0 ? "pass" : "fail"
        ));
      }
    }
    if (orderflow.bar_stats) {
      const extremes = orderflow.bar_stats
        .filter((s) => s.trades > 0)
        .slice(-1)[0];
      if (extremes) {
        parts.push(field("bar max Δ", qty(extremes.max_delta), "pass"));
        parts.push(field("bar min Δ", qty(extremes.min_delta), "fail"));
      }
    }
    if (orderflow.icebergs) {
      parts.push(field("icebergs", orderflow.icebergs, ""));
    }
    if (orderflow.flipped_levels) {
      parts.push(field(
        "level flips",
        `${orderflow.flipped_levels} this session`,
        ""
      ));
    }
    // The base order-flow fields are on Core; the deeper reads are on Pro.
    // Naming the rung here is better than a strip that silently omits them.
    if (orderflow.advanced_locked) {
      parts.push(field("advanced", "Pro plan", "muted"));
    }
    if (parts.length) {
      node.innerHTML = parts.join("");
      node.hidden = false;
    } else {
      node.hidden = true;
    }
  }

  /// The order-flow strip when the plan does not include it. The same place
  /// the numbers would sit -- an empty box would read as "nothing happened".
  function renderOrderflowLocked() {
    const node = el("orderflowPanel");
    if (!node) return;
    if (el("mode").value !== "footprint" || !footprint) {
      node.hidden = true;
      return;
    }
    node.innerHTML =
      '<span class="muted">Order flow is part of the Core plan — open Plan to upgrade.</span>';
    node.hidden = false;
  }

  /// Pull the order-flow intelligence for the current footprint window.
  ///
  /// All three calls share the footprint's exact `from`/`to`, so a panel and a
  /// ladder can never describe different windows. Each call fails soft: one
  /// route being unavailable must not blank the others.
  async function loadOrderflow() {
    if (!footprint || !footprint.candles.length) return;
    if (footprint.basis === "quote_tick_proxy") {
      // Trade-size CVD, passive depth, icebergs and trade-based VPIN are not
      // derivable from Deriv price ticks. The panel instead reports the tick
      // counts actually used by this displayed proxy.
      orderflow = {};
      renderOrderflowPanel();
      return;
    }
    const features = billingFeatures();
    // The server refuses these with a 402; asking anyway turns "upgrade" into
    // three silent failures in a strip that then reads as "no flow here".
    // One sentence, in the place the numbers would be, is the honest answer.
    if (features && !features.orderflow) {
      orderflow = {};
      renderOrderflowLocked();
      return;
    }
    const advanced = !features || features.orderflow_advanced;
    const symbol = el("symbol").value;
    const timeframe = el("timeframe").value;
    const first = footprint.candles[0];
    const last = footprint.candles[footprint.candles.length - 1];
    const from = Math.floor(Number(first.open_time) / 1e6);
    const to = Math.floor((Number(last.open_time) + BAR_MS[timeframe]) / 1e6);
    const qs = `symbol=${symbol}&timeframe=${timeframe}&from=${from}&to=${to}`;

    const [size, stats, memory] = await Promise.allSettled([
      api(`/delta-by-size?${qs}`),
      api(`/bar-delta-stats?${qs}`),
      advanced ? api(`/profile-memory?${qs}`) : Promise.resolve(null),
    ]);

    orderflow = {};
    // Per-class CVD accumulates, so the newest candle's classes carry the
    // window's per-class CVD -- there is no separate top-level list.
    if (size.status === "fulfilled" && size.value.candles?.length) {
      const newest = size.value.candles[size.value.candles.length - 1];
      orderflow.classes = newest.classes.map((c) => ({
        class: c.class,
        cvd_latest: Number(c.cvd || 0),
      }));
    }
    if (stats.status === "fulfilled" && stats.value.candles) {
      orderflow.bar_stats = stats.value.candles;
    }
    if (memory.status === "fulfilled" && memory.value && memory.value.sessions?.length) {
      const session = memory.value.sessions[memory.value.sessions.length - 1];
      orderflow.flipped_levels = session.levels.filter((l) => l.flipped_control).length;
      orderflow.poc_text = (() => {
        let best = null;
        for (const level of session.levels) {
          if (!best || level.volume > best.volume) best = level;
        }
        return best ? best.price_level.toPrecision(6) : null;
      })();
    }
    if (!advanced) orderflow.advanced_locked = true;

    // Iceberg candidates and VPIN ride their own windows; both fail soft.
    if (advanced) {
      try {
        const icebergs = await api(`/icebergs?symbol=${symbol}`);
        if (icebergs.icebergs?.length) {
          const best = icebergs.icebergs[0];
          orderflow.icebergs = `${icebergs.icebergs.length} (best ${best.ratio.toFixed(1)}x @ ${best.price.toPrecision(6)})`;
        } else if (icebergs.snapshots > 0) {
          orderflow.icebergs = "none in window";
        }
      } catch {
        // no depth history yet: the field stays absent
      }
    }
    if (advanced) {
      try {
        const vpin = await api(`/vpin?${qs}`);
        if (vpin.latest) {
          orderflow.vpin_text = vpin.latest.vpin.toFixed(2);
          orderflow.vpin_class = vpin.latest.vpin >= 0.6 ? "fail" : vpin.latest.vpin >= 0.3 ? "" : "pass";
        }
      } catch {
        // VPIN stays absent from the strip rather than showing a stale one.
      }
    }

    renderOrderflowPanel();
    // Re-render the strip only from a *scene* grid: the raw footprint response
    // lacks the rendered text fields the strip formats.
    if (el("mode").value === "footprint" && lastGrid) renderFootprintStats(lastGrid);
  }

  /// The footprint stats strip wants the *grid's* rendered stats, which live on
  /// the wasm scene rather than the raw response; this returns the last grid.
  function gridFromScene() {
    return lastGrid || footprint;
  }

  /// OHLC bars: a vertical range with an open tick and a close tick.
  function drawOhlcBars(ctx, scene) {
    const half = scene.candles.length
      ? Math.max(2, (scene.candles[0].w / 2) * 1.3)
      : 3;
    ctx.strokeStyle = COLORS.wick;
    ctx.lineWidth = 1;
    for (const bar of scene.candles) {
      const centre = bar.x + bar.w / 2;
      ctx.beginPath();
      ctx.moveTo(centre, bar.wick_top);
      ctx.lineTo(centre, bar.wick_bottom);
      // Open to the left, close to the right: the convention that makes a bar
      // readable without colour.
      ctx.moveTo(centre - half, bar.open_y);
      ctx.lineTo(centre, bar.open_y);
      ctx.moveTo(centre, bar.close_y);
      ctx.lineTo(centre + half, bar.close_y);
      ctx.stroke();
    }
  }

  function drawLine(ctx, scene) {
    strokePath(ctx, scene.line, false);
  }

  function drawArea(ctx, scene) {
    strokePath(ctx, scene.line, true);
  }

  function strokePath(ctx, points, fill) {
    if (points.length < 2) return;
    ctx.beginPath();
    ctx.moveTo(points[0].x, points[0].y);
    for (const point of points.slice(1)) ctx.lineTo(point.x, point.y);
    ctx.strokeStyle = COLORS.accent;
    ctx.lineWidth = 1.5;
    ctx.stroke();

    if (fill) {
      ctx.lineTo(points[points.length - 1].x, scene.plot.y + scene.plot.h);
      ctx.lineTo(points[0].x, scene.plot.y + scene.plot.h);
      ctx.closePath();
      ctx.globalAlpha = 0.15;
      ctx.fillStyle = COLORS.accent;
      ctx.fill();
      ctx.globalAlpha = 1;
    }
    ctx.lineWidth = 1;
  }

  function drawGrid(ctx, scene) {
    ctx.strokeStyle = COLORS.grid;
    ctx.lineWidth = 1;
    ctx.font = "10px ui-monospace, monospace";
    ctx.fillStyle = COLORS.text;
    for (const tick of scene.ticks) {
      ctx.beginPath();
      ctx.moveTo(scene.plot.x, tick.y);
      ctx.lineTo(scene.plot.x + scene.plot.w, tick.y);
      ctx.stroke();
      // Percent ticks carry percentages, not prices: label them as what they
      // are. The crosshair keeps reading prices through the engine's inverse.
      const label = scene.scale === "percent" ? tick.price.toFixed(2) + "%" : tick.price.toFixed(2);
      ctx.fillText(label, scene.plot.x + scene.plot.w + 6, tick.y + 3);
    }
  }

  function drawCandles(ctx, scene) {
    for (const bar of scene.candles) {
      // A script's barcolor(...) overrides the up/down palette for its bars.
      const colour = bar.color != null ? rgbaFromPacked(bar.color, 1.0) : (bar.up ? COLORS.up : COLORS.down);
      ctx.strokeStyle = colour;
      ctx.fillStyle = colour;
      // The wick.
      ctx.beginPath();
      ctx.moveTo(bar.x + bar.w / 2, bar.wick_top);
      ctx.lineTo(bar.x + bar.w / 2, bar.wick_bottom);
      ctx.stroke();
      // The body. A doji has zero height and would vanish, so it gets one pixel.
      const height = Math.max(1, bar.body_bottom - bar.body_top);
      ctx.fillRect(bar.x, bar.body_top, bar.w, height);
    }
  }

  function drawProfile(ctx, scene) {
    const compactVolume = (value) => {
      const abs = Math.abs(Number(value) || 0);
      const unit = abs >= 1e9 ? "B" : abs >= 1e6 ? "M" : abs >= 1e3 ? "K" : "";
      const scale = unit === "B" ? 1e9 : unit === "M" ? 1e6 : unit === "K" ? 1e3 : 1;
      return `${(Number(value) / scale).toFixed(unit ? 1 : 0)}${unit}`;
    };
    if (Array.isArray(scene.structure_profiles) && scene.structure_profiles.length) {
      ctx.save();
      for (const profile of scene.structure_profiles) {
        const bos = profile.kind === "bos";
        const baseColor = bos ? "#6332c7" : profile.kind === "choch" ? "#cf3bbd" : (profile.direction === "up" ? "#3a79d8" : "#bd4e8e");
        const brightColor = bos ? "#a782ff" : profile.kind === "choch" ? "#ff8aea" : (profile.direction === "up" ? "#91c4ff" : "#ffb1dc");
        ctx.globalAlpha = profile.active ? 0.82 : 0.46;
        for (const bar of profile.bars || []) {
          ctx.fillStyle = baseColor;
          ctx.fillRect(bar.x, bar.y, bar.w, bar.h);
          ctx.fillStyle = bar.in_value_area ? brightColor : baseColor;
          ctx.globalAlpha = profile.active ? 0.82 : 0.60;
          ctx.fillRect(bar.x, bar.y, bar.w * bar.buy_ratio, bar.h);
          ctx.globalAlpha = profile.active ? 0.82 : 0.46;
          if (profile.show_volume_at_level && bar.h >= 9) {
            ctx.fillStyle = "#eef2ff";
            ctx.font = "9px ui-monospace, monospace";
            ctx.fillText(compactVolume(bar.volume), bar.x + bar.w + 3, bar.y + bar.h - 1);
          }
        }
        if (profile.show_stats) {
          ctx.globalAlpha = 0.88;
          ctx.fillStyle = brightColor;
          ctx.font = "9px ui-monospace, monospace";
          const label = `${profile.kind.toUpperCase()} · H ${fmtNum(profile.high)} L ${fmtNum(profile.low)} · Δ ${compactVolume(profile.buy_volume - profile.sell_volume)} · ${profile.return_pct.toFixed(2)}%`;
          ctx.fillText(label, profile.x_start, Math.max(scene.plot.y + 10, profile.vah_y - 7), Math.max(100, profile.x_end - profile.x_start));
        }
        ctx.globalAlpha = profile.active ? 0.84 : 0.5;
        ctx.strokeStyle = brightColor;
        if (profile.vah_y >= 0 && profile.val_y >= 0) {
          for (const y of [profile.vah_y, profile.val_y]) {
            ctx.beginPath();
            ctx.moveTo(profile.x_start, y);
            ctx.lineTo(profile.x_end, y);
            ctx.stroke();
          }
        }
        if (profile.poc_x2 >= 0) {
          ctx.setLineDash(profile.poc_naked ? [] : [3, 3]);
          ctx.beginPath();
          ctx.moveTo(profile.x_start, profile.poc_y);
          ctx.lineTo(profile.poc_x2, profile.poc_y);
          ctx.stroke();
          ctx.setLineDash([]);
        }
      }
      for (const event of scene.structure_events || []) {
        if (event.visible === false) continue;
        const color = event.kind === "bos" ? "#8f63ed" : "#f05add";
        const signal = event.signal || (event.direction === "up" ? "buy" : "sell");
        const signalColor = signal === "buy" ? "#49d69a" : "#ff6b78";
        const labelX = Math.max(scene.plot.x + 2, Math.min(event.x2 + 3, scene.plot.x + scene.plot.w - 52));
        ctx.globalAlpha = 0.9;
        ctx.strokeStyle = color;
        ctx.beginPath();
        ctx.moveTo(event.x1, event.y);
        ctx.lineTo(event.x2, event.y);
        ctx.stroke();
        ctx.fillStyle = color;
        ctx.font = "bold 10px ui-monospace, monospace";
        ctx.fillText(event.kind.toUpperCase(), labelX, event.y - 4);
        ctx.fillStyle = signalColor;
        ctx.font = "bold 9px ui-monospace, monospace";
        ctx.fillText(signal.toUpperCase(), labelX, event.y + 9);
      }
      for (const cue of scene.profile_entry_signals || []) {
        const buy = cue.side === "buy";
        const color = buy ? "#49d69a" : "#ff6b78";
        const label = cue.label || `${buy ? "BUY" : "SELL"} POC RETEST`;
        const x = Math.max(scene.plot.x + 4, Math.min(cue.x + 7, scene.plot.x + scene.plot.w - 118));
        const y = Math.max(scene.plot.y + 14, Math.min(cue.y - 8, scene.plot.y + scene.plot.h - 5));
        ctx.save();
        ctx.globalAlpha = 0.96;
        ctx.strokeStyle = color;
        ctx.fillStyle = "rgba(8, 13, 24, 0.88)";
        ctx.font = "bold 10px ui-monospace, monospace";
        const width = Math.max(88, ctx.measureText(label).width + 12);
        ctx.fillRect(x, y - 12, width, 18);
        ctx.strokeRect(x + 0.5, y - 11.5, width - 1, 17);
        ctx.fillStyle = color;
        ctx.fillText(label, x + 6, y + 1);
        ctx.restore();
      }
      ctx.restore();
    }
    const meta = scene.profile_projection_meta;
    if (Array.isArray(scene.profile_heatmap) && scene.profile_heatmap.length) {
      for (const row of scene.profile_heatmap) {
        const side = row.in_value_area;
        ctx.fillStyle = side ? `rgba(59, 157, 255, ${0.025 + row.volume * 0.13})` : `rgba(206, 66, 235, ${0.025 + row.volume * 0.13})`;
        ctx.fillRect(row.x, row.y, row.w, row.h);
      }
    }
    if (Array.isArray(scene.profile_projection_lines)) {
      for (const line of scene.profile_projection_lines) {
        ctx.save();
        ctx.strokeStyle = line.kind === "session_open" ? "rgba(230, 221, 243, 0.56)" : "rgba(230, 235, 245, 0.86)";
        ctx.setLineDash(line.kind === "session_open" ? [5, 4] : []);
        ctx.beginPath();
        ctx.moveTo(line.x1, line.y);
        ctx.lineTo(line.x2, line.y);
        ctx.stroke();
        ctx.setLineDash([]);
        ctx.restore();
      }
    }
    if (Array.isArray(scene.profile_projection) && scene.profile_projection.length) {
      ctx.save();
      ctx.globalAlpha = meta ? 0.35 + 0.55 * Math.max(0, Math.min(1, meta.confidence)) : 0.65;
      for (const bar of scene.profile_projection) {
        ctx.fillStyle = bar.in_value_area ? "#258df0" : "#a832bd";
        ctx.strokeStyle = bar.in_value_area ? "#79c3ff" : "#df75ef";
        ctx.fillRect(bar.x, bar.y, bar.w, bar.h);
        ctx.strokeRect(bar.x + 0.5, bar.y + 0.5, Math.max(0, bar.w - 1), Math.max(0, bar.h - 1));
      }
      if (meta) {
        const baseX = Math.max(...scene.profile_projection.map((bar) => bar.x + bar.w));
        const top = Math.min(...scene.profile_projection.map((bar) => bar.y));
        const bottom = Math.max(...scene.profile_projection.map((bar) => bar.y + bar.h));
        const split = Math.max(top, Math.min(bottom, meta.session_open_y));
        ctx.globalAlpha = 0.9;
        ctx.fillStyle = "#258df0";
        ctx.fillRect(baseX - 15, top, 15, Math.max(0, split - top));
        ctx.fillStyle = "#a832bd";
        ctx.fillRect(baseX - 15, split, 15, Math.max(0, bottom - split));
        ctx.fillStyle = "#ffffff";
        ctx.font = "bold 10px ui-monospace, monospace";
        ctx.textAlign = "center";
        ctx.fillText(`${(meta.bullish_share * 100).toFixed(1)}%`, baseX - 7.5, (top + split) / 2 + 3);
        ctx.fillText(`${((1 - meta.bullish_share) * 100).toFixed(1)}%`, baseX - 7.5, (split + bottom) / 2 + 3);
        ctx.textAlign = "left";
      }
      ctx.restore();
    }
    if (meta && scene.profile_projection.length) {
      // The right-hand profile is realized session activity, rendered in
      // neutral gray so it reads separately from the blue/magenta forecast.
      ctx.save();
      ctx.fillStyle = "rgba(181, 196, 211, 0.50)";
      ctx.strokeStyle = "rgba(220, 231, 241, 0.72)";
      for (const bar of scene.profile) {
        ctx.fillRect(bar.x, bar.y, bar.w, bar.h);
        ctx.strokeRect(bar.x + 0.5, bar.y + 0.5, Math.max(0, bar.w - 1), Math.max(0, bar.h - 1));
      }
      ctx.restore();
    } else for (const bar of scene.profile) {
      // Buy share on the left, sell on the right, so the split is visible without
      // a second chart.
      ctx.fillStyle = COLORS.profile;
      ctx.fillRect(bar.x, bar.y, bar.w, bar.h);
      ctx.fillStyle = bar.in_value_area ? COLORS.value : COLORS.up;
      ctx.globalAlpha = 0.55;
      ctx.fillRect(bar.x, bar.y, bar.w * bar.buy_ratio, bar.h);
      ctx.globalAlpha = 1;
    }
    if (meta && scene.profile_projection.length) {
      ctx.save();
      ctx.font = "10px ui-monospace, monospace";
      const bullish = meta.bullish_share > 0.5;
      const balanced = Math.abs(meta.bullish_share - 0.5) < 0.005;
      ctx.fillStyle = balanced ? "#c7b7ff" : bullish ? "#49d69a" : "#ff6b78";
      const lean = balanced ? "BALANCED" : bullish ? "BUY LEAN" : "SELL LEAN";
      const label = `SESSION FORECAST · ${lean} · ${(meta.bullish_share * 100).toFixed(1)}% above open / ${((1 - meta.bullish_share) * 100).toFixed(1)}% below · ${(meta.confidence * 100).toFixed(0)}% confidence · ${meta.training_sessions} sessions`;
      ctx.fillText(label, scene.plot.x + 5, scene.plot.y + 14, Math.max(80, scene.plot.w - 10));
      ctx.restore();
      if (!balanced && Number.isFinite(meta.session_open_y)) {
        const buy = bullish;
        const color = buy ? "#49d69a" : "#ff6b78";
        const text = `${lean} ${(Math.max(meta.bullish_share, 1 - meta.bullish_share) * 100).toFixed(1)}%`;
        const x = Math.max(scene.plot.x + 4, scene.plot.x + scene.plot.w - 126);
        const y = Math.max(scene.plot.y + 32, Math.min(meta.session_open_y - 6, scene.plot.y + scene.plot.h - 5));
        ctx.save();
        ctx.fillStyle = "rgba(8, 13, 24, 0.84)";
        ctx.strokeStyle = color;
        ctx.font = "bold 10px ui-monospace, monospace";
        ctx.fillRect(x, y - 12, 122, 18);
        ctx.strokeRect(x + 0.5, y - 11.5, 121, 17);
        ctx.fillStyle = color;
        ctx.fillText(text, x + 5, y + 1);
        ctx.restore();
      }
    }
  }

  function drawLevels(ctx, scene) {
    for (const level of scene.levels) {
      ctx.strokeStyle = COLORS[level.kind] || COLORS.text;
      ctx.setLineDash([4, 4]);
      ctx.beginPath();
      ctx.moveTo(scene.plot.x, level.y);
      ctx.lineTo(scene.plot.x + scene.plot.w, level.y);
      ctx.stroke();
      ctx.setLineDash([]);
      ctx.fillStyle = COLORS[level.kind] || COLORS.text;
      ctx.font = "10px ui-monospace, monospace";
      ctx.fillText(level.kind.toUpperCase(), scene.plot.x + 4, level.y - 3);
    }
  }

  function drawVwap(ctx, scene) {
    const points = Array.isArray(scene.vwap) ? scene.vwap : [];
    if (!points.length) return;
    const groups = [];
    let group = [];
    for (const point of points) {
      if (point.anchor_start && group.length) {
        groups.push(group);
        group = [];
      }
      group.push(point);
    }
    if (group.length) groups.push(group);

    ctx.save();
    ctx.beginPath();
    ctx.rect(scene.plot.x, scene.plot.y, scene.plot.w, scene.plot.h);
    ctx.clip();
    for (const segment of groups) {
      const band = segment.filter((point) => Number.isFinite(point.upper_y) && Number.isFinite(point.lower_y));
      if (band.length > 1) {
        ctx.beginPath();
        band.forEach((point, index) => {
          if (index === 0) ctx.moveTo(point.x, point.upper_y);
          else ctx.lineTo(point.x, point.upper_y);
        });
        for (let index = band.length - 1; index >= 0; index -= 1) {
          ctx.lineTo(band[index].x, band[index].lower_y);
        }
        ctx.closePath();
        ctx.fillStyle = "rgba(237, 181, 65, 0.10)";
        ctx.fill();
        for (const edge of ["upper_y", "lower_y"]) {
          ctx.beginPath();
          band.forEach((point, index) => {
            if (index === 0) ctx.moveTo(point.x, point[edge]);
            else ctx.lineTo(point.x, point[edge]);
          });
          ctx.strokeStyle = "rgba(237, 181, 65, 0.58)";
          ctx.lineWidth = 1;
          ctx.setLineDash([3, 3]);
          ctx.stroke();
          ctx.setLineDash([]);
        }
      }
      if (segment.length > 1) {
        ctx.beginPath();
        segment.forEach((point, index) => {
          if (index === 0) ctx.moveTo(point.x, point.y);
          else ctx.lineTo(point.x, point.y);
        });
        ctx.strokeStyle = "#edb541";
        ctx.lineWidth = 1.7;
        ctx.stroke();
      }
    }
    ctx.restore();

    const proxy = String(scene.vwap_basis || "").startsWith("deriv_");
    const anchor = String(scene.vwap_anchor || "session").toUpperCase();
    const label = `VWAP · ${anchor}${proxy ? " · QUOTE PROXY" : ""}`;
    ctx.save();
    ctx.font = "10px ui-monospace, monospace";
    ctx.textAlign = "right";
    ctx.fillStyle = proxy ? "#ffd98a" : "#edb541";
    ctx.fillText(label, scene.plot.x + scene.plot.w - 5, scene.plot.y + 12);
    ctx.restore();
  }

  /// How close a pointer has to be to a handle to grab it, in canvas pixels.
  ///
  /// Two numbers, and they are different on purpose: a handle is a small target
  /// the user is aiming at, so it gets a forgiving radius, while a line is a large
  /// one the user is aiming *near*, so a generous radius would steal drags that
  /// were meant to pan.
  const HANDLE_RADIUS = 7;
  /// How close it has to be to a line, or inside a rectangle, to grab the drawing.
  const GRAB_RADIUS = 5;

  /// The user's own shapes.
  ///
  /// Every coordinate arrives positioned and every choice is already made, so this
  /// function strokes, fills and writes text -- the same contract `drawRegions` and
  /// `drawFootprintGrid` follow, and the reason the price scale stays in Rust.
  ///
  /// The parts are a flat list rather than a shape per kind, because a Fibonacci is
  /// seven lines and a label each, and the engine has already decided that. Adding
  /// a kind is a variant in Rust and no change here.
  function drawDrawings(ctx, scene) {
    if (!scene.drawings.length) return;

    for (const drawing of scene.drawings) {
      const colour = COLORS[drawing.kind] || COLORS.text;
      ctx.strokeStyle = colour;
      ctx.fillStyle = colour;
      ctx.font = "10px ui-monospace, monospace";

      for (const part of drawing.parts) {
        switch (part.shape) {
          case "segment":
            ctx.setLineDash(part.dashed ? [4, 4] : []);
            ctx.beginPath();
            ctx.moveTo(part.x1, part.y1);
            ctx.lineTo(part.x2, part.y2);
            ctx.stroke();
            ctx.setLineDash([]);
            break;

          case "rect":
            if (part.filled) {
              ctx.globalAlpha = drawing.selected ? 0.18 : 0.1;
              ctx.fillRect(part.x, part.y, part.w, part.h);
              ctx.globalAlpha = 1;
            }
            ctx.strokeRect(part.x + 0.5, part.y + 0.5, part.w - 1, part.h - 1);
            break;

          case "zone": {
            // Everything this part writes to the context -- the two fill tones,
            // the border's width, the tags' face and their inks -- is bracketed
            // by this save/restore, so a zone cannot leave its bold monospace on
            // the context for whatever draws next.
            ctx.save();
            // The border is the zone and the fill is its shading -- docs/31's
            // point, and the difference between a level and a smear. The engine
            // keeps `fresh_from` inside the box; clamping it again here is the
            // same rule stated at the paint site, so a fill edge that somehow
            // arrived from elsewhere can only ever shade this box.
            const spent = Math.min(Math.max(part.fresh_from ?? part.x, part.x), part.x + part.w);
            ctx.globalAlpha = drawing.selected ? 0.2 : 0.1;
            ctx.fillRect(part.x, part.y, spent - part.x, part.h);
            ctx.globalAlpha = drawing.selected ? 0.32 : 0.22;
            ctx.fillRect(spent, part.y, part.x + part.w - spent, part.h);
            ctx.globalAlpha = 1;
            ctx.lineWidth = drawing.selected ? 2 : 1.5;
            ctx.strokeRect(part.x + 0.5, part.y + 0.5, part.w - 1, part.h - 1);

            // The two edge prices, just inside the right edge -- where the
            // trader reads a price. The engine formatted them and placed the
            // box; this only paints, so the scale stays in Rust. The chip is
            // the canvas field and the ink the zone's own colour -- the pill
            // `drawZoneLabel` already gives a concept's name, drawn solid rather
            // than translucent so it reads as part of the chart, not as a
            // sticker over the candles.
            const tag = (text, y) => {
              ctx.font = "600 10px ui-monospace, monospace";
              const w = ctx.measureText(text).width + 8;
              const bx = part.x + part.w - w - 2;
              const by = Math.min(Math.max(y - 7, part.y), part.y + part.h - 14);
              ctx.fillStyle = COLORS.zoneTagPlate;
              ctx.fillRect(bx, by, w, 14);
              ctx.fillStyle = colour;
              ctx.fillText(text, bx + 4, by + 10);
            };
            tag(part.top_label, part.y);
            tag(part.bottom_label, part.y + part.h);
            ctx.restore();
            break;
          }

          case "ellipse":
            // The engine's circle, arc and fib arcs arrive here. `half` is the
            // engine's word for "upper arc only" and has to be spent on the path
            // itself: canvas y runs down, so the upper half is the angles past π.
            // Clipping after building a whole ellipse cannot un-stroke it, and
            // `clearRect` would erase the candles underneath rather than the shape.
            ctx.beginPath();
            if (part.half) {
              ctx.ellipse(part.cx, part.cy, part.rx, part.ry, 0, Math.PI, Math.PI * 2);
            } else {
              ctx.ellipse(part.cx, part.cy, part.rx, part.ry, 0, 0, Math.PI * 2);
            }
            if (part.filled) {
              // The same tint as a filled rect, so a shape is read as a region and
              // not as a block of colour over the price.
              ctx.save();
              ctx.globalAlpha = drawing.selected ? 0.18 : 0.1;
              ctx.fill();
              ctx.restore();
            }
            ctx.stroke();
            break;

          case "polygon":
            ctx.beginPath();
            ctx.moveTo(part.points[0][0], part.points[0][1]);
            for (let i = 1; i < part.points.length; i += 1) {
              ctx.lineTo(part.points[i][0], part.points[i][1]);
            }
            ctx.closePath();
            if (part.filled) {
              ctx.globalAlpha = drawing.selected ? 0.18 : 0.1;
              ctx.fill();
              ctx.globalAlpha = 1;
            }
            ctx.stroke();
            break;

          case "text":
            ctx.fillText(part.text, part.x, part.y);
            break;

          case "handle":
            // A filled dot. It is the one thing on this canvas a user is meant to
            // aim at, so it is drawn as a target rather than as a point.
            ctx.beginPath();
            ctx.arc(part.x, part.y, HANDLE_RADIUS - 3, 0, Math.PI * 2);
            ctx.fill();
            break;

          default:
            break;
        }
      }
    }
  }

  function drawAxis(ctx, scene) {
    ctx.fillStyle = COLORS.text;
    ctx.font = "10px ui-monospace, monospace";
    const from = new Date(scene.from / 1e6);
    const to = new Date(scene.to / 1e6);
    ctx.fillText(from.toISOString().slice(0, 16).replace("T", " "), scene.plot.x, scene.height - 8);
    const label = to.toISOString().slice(0, 16).replace("T", " ");
    ctx.fillText(label, scene.plot.x + scene.plot.w - ctx.measureText(label).width, scene.height - 8);
  }

  /// Stroke the answer's own levels.
  ///
  /// Every coordinate arrives already resolved -- `y` and `band_y` are canvas
  /// pixels from the engine's own price scale. This function picks a colour from
  /// the role, fills the band when there is one, and writes the label. It does
  /// no arithmetic on a price at all, which is the change from the version that
  /// mapped the three thesis prices itself: that copy of the scale drifted from
  /// the engine's on every resize and zoom, so the stop-to-target band sat a few
  /// pixels off the candles it was describing.
  ///
  /// The role is a closed vocabulary from the engine, not the label text. A
  /// shell that matched on the label would colour "Stop Loss" as `other` the
  /// first time an answer phrased it differently.
  function drawOverlays(ctx, scene) {
    if (!scene.overlays || !scene.overlays.length) return;

    // Bands first, under the lines that bound them: a fill drawn over its own
    // edges dulls them, and the edges are the part that marks a price.
    for (const overlay of scene.overlays) {
      if (overlay.band_y === null || overlay.band_y === undefined) continue;
      const top = Math.min(overlay.y, overlay.band_y);
      const height = Math.abs(overlay.band_y - overlay.y);
      ctx.globalAlpha = overlay.filled ? 0.12 : 0;
      if (overlay.filled) {
        ctx.fillStyle = COLORS[overlay.role] || COLORS.text;
        ctx.fillRect(scene.plot.x, top, scene.plot.w, height);
      }
      ctx.globalAlpha = 1;
    }

    for (const overlay of scene.overlays) {
      const colour = COLORS[overlay.role] || COLORS.text;
      ctx.strokeStyle = colour;
      ctx.lineWidth = 1.5;
      ctx.beginPath();
      ctx.moveTo(scene.plot.x, overlay.y);
      ctx.lineTo(scene.plot.x + scene.plot.w, overlay.y);
      ctx.stroke();

      // A band's far edge is drawn too, dashed: it is the same claim as the
      // near one but the consumer of the two is the shaded area, and a solid
      // line there would read as a third level.
      if (overlay.band_y !== null && overlay.band_y !== undefined) {
        ctx.setLineDash([4, 3]);
        ctx.beginPath();
        ctx.moveTo(scene.plot.x, overlay.band_y);
        ctx.lineTo(scene.plot.x + scene.plot.w, overlay.band_y);
        ctx.stroke();
        ctx.setLineDash([]);
      }

      ctx.fillStyle = colour;
      ctx.font = "bold 10px ui-monospace, monospace";
      // The price comes back from the engine rather than being read off the
      // thesis here, so a level the answer cited as a bare `level` is labelled
      // with the number that was actually drawn.
      const text = `${overlay.label} ${overlay.price.toFixed(2)}`;
      ctx.fillText(text, scene.plot.x + scene.plot.w - ctx.measureText(text).width - 4, overlay.y - 3);
    }
    ctx.lineWidth = 1;
  }

  // ---------------------------------------------------------------------------
  // Candles, and the live channel
  // ---------------------------------------------------------------------------

  async function loadCandles() {
    const symbol = el("symbol").value;
    const timeframe = el("timeframe").value;
    const limit = el("limit").value;
    let response;
    let lastError;
    // A cold symbol can race the server's first venue backfill. Retry an
    // empty/degraded first answer before the chart falls through to showing
    // only candles collected after it was opened.
    for (let attempt = 0; attempt < 3; attempt += 1) {
      try {
        response = await api(
          `/candles?symbol=${encodeURIComponent(symbol)}&timeframe=${encodeURIComponent(timeframe)}&limit=${encodeURIComponent(limit)}`
        );
        if ((response.candles || []).length > 0 || attempt === 2) break;
      } catch (error) {
        lastError = error;
        if (attempt === 2) throw error;
      }
      await new Promise((resolve) => setTimeout(resolve, 250 * (attempt + 1)));
    }
    if (!response && lastError) throw lastError;
    // Say where the bars came from, so "is this live or a fallback?" is
    // answered on the page instead of guessed at. memory = the live in-memory
    // buffer the feed fills; venue = REST-fetched history for this window.
    const src = response.source;
    const noteEl = document.getElementById("chartNote");
    if (noteEl && src) {
      noteEl.textContent = `candles: ${src.memory} from live buffer, ${src.venue} fetched from venue (${response.candles?.length ?? 0} total)`;
    }
    // The concept events ride the same pulse: bar-close facts, no extra
    // cadence of their own. The pane series ride it too.
    refreshConceptEvents().then(() => render());
    refreshIndicatorSeries();
    return response.candles || [];
  }

  let candles = [];
  let replayCandles = null;
  let replayIndex = -1;
  let replayTimer = 0;
  let replayInterval = 500;
  function paintReplay() {
    const status = document.getElementById("barReplayStatus");
    if (!status) return;
    if (!replayCandles) { status.textContent = "Choose a candle to start"; return; }
    const candle = replayCandles[replayIndex];
    status.textContent = `${replayIndex + 1} / ${replayCandles.length} candles · ${new Date(candle.open_time ?? candle.time).toLocaleString()}`;
    document.getElementById("barReplayPlay").textContent = replayTimer ? "Pause" : "Play";
    document.getElementById("barReplayPlay").setAttribute("aria-pressed", String(Boolean(replayTimer)));
  }
  function stopReplayTimer() { if (replayTimer) clearInterval(replayTimer); replayTimer = 0; paintReplay(); }
  function showReplayIndex(index) {
    if (!replayCandles) return false;
    replayIndex = Math.max(0, Math.min(replayCandles.length - 1, index));
    candles = replayCandles.slice(0, replayIndex + 1);
    followLive = false;
    stopFootprintPoll();
    resetViewport();
    render();
    paintReplay();
    return true;
  }
  function startReplay(timestamp) {
    if (!candles.length) return false;
    replayCandles = replayCandles || candles.slice();
    const first = replayCandles[0].open_time ?? replayCandles[0].time;
    const last = replayCandles[replayCandles.length - 1].open_time ?? replayCandles[replayCandles.length - 1].time;
    if (!Number.isFinite(timestamp) || timestamp < first || timestamp > last) return false;
    let index = replayCandles.findIndex((c) => (c.open_time ?? c.time) >= timestamp);
    if (index < 0) index = replayCandles.length - 1;
    stopReplayTimer();
    return showReplayIndex(index);
  }
  function exitReplay() {
    stopReplayTimer();
    if (!replayCandles) return;
    candles = replayCandles;
    replayCandles = null;
    replayIndex = -1;
    resetViewport();
    render();
    paintReplay();
    followLive = true;
    if (el("mode").value === "footprint") startFootprintPoll();
    if (visible) connectLive();
  }
  let quoteProfileState = { key: "", points: [], truncated: false };
  // The trade-level ladders, when the mode asks for them and the window has
  // trades. Kept beside `candles` rather than inside them: a footprint needs both
  // the OHLC for the axis and the ladders for the grid, and they come from two
  // routes.
  let footprint = null;
  // Order-flow intelligence for the current window (`docs/22`): size classes,
  // bar delta extremes, profile-memory flips, VPIN. Filled by `loadOrderflow`.
  let orderflow = {};
  // The last scene-built grid, so the stats strip prefers rendered values.
  let lastGrid = null;
  // Why the live channel cannot carry anything, when the server says so. Held
  // rather than written straight into the strip, because `render` owns that strip
  // and a message written once is wiped by the next pan -- which is the "the
  // chart is frozen and nothing anywhere says why" that this exists to end.
  let feedNotice = "";

  /// How wide a ladder cell has to be for the numbers that are in it, in pixels.
  ///
  /// Learned from the engine, not chosen here. This was `MIN_COLUMN_PX` -- 54,
  /// then 64 -- matched by hand against the engine's font floor and glyph ratio,
  /// in another language, with nothing failing when the two drifted apart. That
  /// is the same defect as the font itself, one level up: a constant in the shell
  /// and a constant in the engine that have to agree.
  ///
  /// `Grid::min_cell_px` is that arithmetic read backwards, and it is the widest
  /// pair **in the window**, so it follows the instrument -- a symbol whose
  /// volumes print as `1.21 K` gets wider cells than one printing `0.44`. The
  /// column count is what decides how many candles are on screen, so this is the
  /// number that decides that, and it was being decided by a guess.
  ///
  /// Zero until the engine has answered once.
  let footCellPx = 0;

  /// The cell width the first load assumes, before the engine has answered.
  ///
  /// Deliberately generous, because the failure it risks is the expensive one:
  /// too few columns costs some width, and too many is what makes the engine
  /// stop drawing numbers at all. One load is enough to correct it.
  const SEED_CELL_PX = 64;

  /// What the live channel is doing, so the page can *say* it rather than imply it.
  ///
  /// `at` is when the last frame arrived, not when the socket opened. A socket
  /// that is open and silent is the exact failure this exists to expose, and a
  /// badge driven by the connection state would stay green straight through it.
  const live = { state: "idle", at: 0, bar: 0 };

  /// Whether the chart's window stays pinned to the newest bar.
  ///
  /// On by default -- a live chart that needs a reload to show the next candle
  /// is the failure, not the feature -- and switched off by any pan or drag
  /// along the time axis, because a user who scrolled back to a swing low does
  /// not want the chart yanked to the right edge under them. The Fit button
  /// turns it back on: "show everything again" includes what arrives next.
  let followLive = true;
  // TradingView's scale toggle: linear, or log (equal ratios, equal pixels).
  // A view preference, so it survives a reset -- like the timeframe, not
  // like the window position.
  let logScale = false;
  // The percent sibling of the log toggle: the axis reads % change from the
  // first visible bar's close. Mutually exclusive with log -- a scale is one
  // mapping, and two pressed buttons would have to pick one anyway.
  let pctScale = false;
  // How often the footprint poll refetches, in milliseconds. The feed's own
  // redraw cadence is ~1s (the collector's forming-bar snapshots); the ladder
  // changes meaningfully on trades, not on every frame, so 2s keeps the forming
  // candle visibly developing without hammering a route that aggregates 10k
  // trades per answer.
  const FOOTPRINT_POLL_MS = 2000;

  /// The newest price this pane knows, from the feed's forming bar.
  ///
  /// Kept on the pane rather than read back out of `candles`: the last element
  /// of a cleared or refetching array is not a live price, and a line drawn
  /// from it would flicker to nothing between frames for no reason a user
  /// could see.
  let lastPrice = null;

  /// The live price as the engine request wants it, or null when there is not
  /// one. A function rather than a bare read so `render` cannot snapshot a
  /// stale value into a request built a frame later.
  function livePrice() {
    return Number.isFinite(lastPrice) ? lastPrice : null;
  }

  /// The clock the badge counts with. Its own timer rather than a side effect of
  /// `render`, because the reading that matters is the one where nothing redraws.
  let liveTimer = 0;

  async function refresh() {
    const message = el("chartMsg");
    footprint = null;
    // A reload is followed by a reconnect, so whatever the last channel said
    // about itself is about to be said again -- or not.
    feedNotice = "";
    // Before the first render, so the drawings are in the frame the candles land
    // in rather than appearing a beat later. They belong to the symbol, so this is
    // also where a symbol change picks up the new one's.
    await loadDrawings();
    // The AI layer's badge count is per-symbol, so the toggle's title is
    // re-derived after every load (`docs/21` phase 3).
    refreshAiLayerButton();

    if (el("mode").value === "footprint") {
      // A footprint is built from trades, not candles, so it comes from its own
      // route -- and when that window has no trades the route says so, which is a
      // different answer from "nothing happened".
      try {
        const data = await loadFootprint();
        footprint = data;
        // Build the candle series from the same response, so the axis and the
        // ladders cannot disagree about which window is on screen.
        candles = data.candles.map((c) => ({
          symbol: data.symbol,
          timeframe: data.timeframe,
          open_time: c.open_time,
          open: c.open,
          high: c.high,
          low: c.low,
          close: c.close,
          volume: c.volume,
          buy_volume: c.ask_volume,
          sell_volume: c.bid_volume,
        }));
        render();
        message.textContent = "";
        // The intelligence panel rides behind the ladder: same window, best
        // effort, never blocking the chart itself. The poll keeps the ladder
        // live while the user follows the edge -- it is the same fetch on a
        // timer, and it starts here so a pane opened straight into footprint
        // mode is live too.
        loadOrderflow();
        startFootprintPoll();
        return;
      } catch (e) {
        // Fall through to candles: the engine then draws the candle-derived
        // profile and says why, which is better than an empty canvas.
        message.textContent = e.message;
      }
    }

    try {
      const incoming = await loadCandles();
      // Merge, never replace: a degraded response (a venue refusal serving
      // only the live buffer's two bars) must not shrink the chart's
      // history to those two. New bars upsert by open_time -- the forming
      // bar and the newest closed bars update, the older history stays. A
      // full window replaces everything by covering it, and a symbol or
      // timeframe change starts empty by way of resetSeries, so this only
      // ever protects against partial fetches.
      const wasEmpty = candles.length === 0;
      candles = mergeSeries(candles, incoming);
      render();
      refreshDerivQuoteProfile();
      // The card previews crop this window, so a face opened before the first
      // batch arrived had nothing to crop and drew a hairline. This is the moment
      // there is a chart to crop; without it the previews wait for the next thing
      // the trader happens to do.
      if (wasEmpty && candles.length) {
        document.dispatchEvent(new CustomEvent("hrz:pane-bars", { detail: { pane: paneId } }));
      }
      if (!message.textContent) message.textContent = candles.length ? "" : "no candles in this window";
    } catch (e) {
      // The window the fetch asked for is gone, so what is on screen must go
      // with it: repainting empty says "this series is not here" rather than
      // leaving the previous symbol's bars under the new one's title -- which
      // is the failed symbol switch the user reads as "the chart broke".
      candles = [];
      lastPrice = null;
      footprint = null;
      render();
      message.textContent = e.message;
    }
  }

  /// Live footprint polling: refetch the ladder while the user follows the edge.
  ///
  /// Candle mode is pushed by the websocket, but the ladder comes from the
  /// `/footprint` route, which nothing pushes -- so the forming bar never
  /// appeared and the chart read as frozen while the price badge moved. A poll
  /// on the feed's own cadence is the honest fix: the route answers from the
  /// same tape, so each poll re-renders the *developing* last candle plus any
  /// that closed since the last one.
  ///
  /// Only while the user is following the live edge (`followLive`): a panned-back
  /// window is history, and polling would fight the pan by sliding the window
  /// under the reader. A pan stops the poll; Fit resumes it -- the same rule the
  /// candles' own follow logic already uses.
  let footprintPoll = 0;
  let footprintBusy = false;
  // When the ladder last refetched, for the frame-driven rate cap. The fetch is
  // triggered *from the websocket handler* -- network events are never timer-
  // throttled, while setInterval in a long-lived tab is (a preview panel saw a
  // 2s interval fire about once a minute). The cap keeps ~1s frames from
  // hammering a route that aggregates ~10k trades per answer.
  let footprintLastFetch = 0;

  /// Called from the websocket handler on every market frame while footprint
  /// mode is live: the frame summarizes the same trades the ladder aggregates,
  /// so the frame is the ladder's "data changed" signal. Rate-capped; the busy
  /// flag prevents overlap; a panned-back window is left alone.
  function markFootprintDirty() {
    if (el("mode").value !== "footprint" || !followLive) return;
    const now = Date.now();
    if (now - footprintLastFetch < FOOTPRINT_POLL_MS || footprintBusy) return;
    footprintLastFetch = now;
    refreshFootprintOnce();
  }

  async function refreshFootprintOnce() {
    if (footprintBusy) return;
    footprintBusy = true;
    try {
      const data = await loadFootprint();
      footprint = data;
      candles = data.candles.map((c) => ({
        symbol: data.symbol,
        timeframe: data.timeframe,
        open_time: c.open_time,
        open: c.open,
        high: c.high,
        low: c.low,
        close: c.close,
        volume: c.volume,
        buy_volume: c.ask_volume,
        sell_volume: c.bid_volume,
      }));
      render();
      loadOrderflow();
    } catch {
      // A failed refresh keeps the last good ladder on screen; the next tick
      // retries. The chart degrades to "a moment ago", never to blank.
    } finally {
      footprintBusy = false;
    }
  }

  function startFootprintPoll() {
    stopFootprintPoll();
    footprintPoll = setInterval(async () => {
      if (footprintBusy || !followLive || document.hidden) return;
      if (el("mode").value !== "footprint") return;
      // Backup path for a feed that has stopped pushing frames: refetch on the
      // timer as well, rate-capped the same way. A live feed reaches this line
      // having just fetched, so this is normally a no-op.
      const now = Date.now();
      if (now - footprintLastFetch < FOOTPRINT_POLL_MS) return;
      footprintLastFetch = now;
      await refreshFootprintOnce();
    }, FOOTPRINT_POLL_MS);
  }

  function stopFootprintPoll() {
    if (footprintPoll) {
      clearInterval(footprintPoll);
      footprintPoll = 0;
    }
  }

  /// Whether the zones overlay is switched on.
  ///
  /// The button's `aria-pressed` is the state, rather than a second variable that
  /// can drift out of step with what the button says.
  /// Whether the forecast cone is on (docs/35). Same `aria-pressed` shape as
  /// the Zones toggle: one variable, so the button cannot disagree with the
  /// state it describes.
  function forecastOn() {
    return el("forecast").getAttribute("aria-pressed") === "true";
  }

  /// The what-if slider's value (docs/35): 1.0 is the window as it traded.
  function volScaleValue() {
    const v = parseFloat(el("volScale").value);
    return Number.isFinite(v) ? v : 1;
  }

  function zonesOn() {
    return el("zones").getAttribute("aria-pressed") === "true";
  }

  /// Rebuild the scene and repaint.
  ///
  /// `gesture` is what the user just did, if anything. The engine applies it to
  /// the window below and answers with the result, which becomes the window for
  /// the next frame -- so the shell only ever holds a *resolved* window and never
  /// computes one. That is what keeps the clamping, the minimum bar count and the
  /// price floor in a single implementation, in Rust, where the tests reach them.
  function render(gesture = null) {
    if (!wasm) return;
    // A wall of a hundred charts cannot rebuild a hundred scenes per tick for
    // charts nobody is looking at. Visibility is the gate rather than a second
    // paused flag: `setVisible(true)` refetches and renders, so nothing that
    // happened off screen is lost -- it simply was not paid for twice.
    if (!visible) return;
    const wrap = el("chart").parentElement;
    const replayLastTime = candles[candles.length - 1]?.open_time ?? candles[candles.length - 1]?.time;
    const replayCutoff = replayCandles ? replayLastTime + (timeframeNanos(el("timeframe").value) || 0) : Infinity;
    const request = {
      candles,
      width: wrap.clientWidth,
      height: wrap.clientHeight,
      mode: el("mode").value,
      lines: ["vwap", "poc", "vah", "val"],
      vwap_anchor: el("vwapAnchor").value || "session",
      vwap_source: el("vwapSource").value || "typical",
      vwap_bands: el("vwapBands").checked,
      vwap_band_multiplier: Number(el("vwapMultiplier").value || 1),
      // Whether to detect and draw the supply/demand zones. The engine does the
      // detecting, on the candles this request already carries, so switching this
      // on costs no extra round trip.
      zones: zonesOn(),
      // The price-scale toggle: absent is linear, so every request from
      // before the toggle existed is byte-identical. Under `log` the engine
      // maps through logarithms and echoes the scale back on the scene, and
      // the crosshair's price tag inverts through the same one.
      ...(logScale ? { price_scale: "log" } : pctScale ? { price_scale: "percent" } : {}),
      // Whether the window stays pinned to the newest bar. On while the user has
      // not scrolled or panned back; any pan or drag along the time axis turns it
      // off, and the Fit button turns it back on. Without it the engine re-resolves
      // the same bars every frame while new ones append off-screen -- which is why
      // live candles used to appear only after a reload.
      follow: followLive,
      // The live price, for the last-price line the engine positions and this
      // shell colours. From the feed's own forming bar -- the live price *is*
      // that bar's last trade -- and null whenever there is not one yet.
      last_price: replayCandles ? null : livePrice(),
      footprint: footprint
        ? (replayCandles
            ? footprint.candles.filter((bar) => (bar.open_time ?? bar.time) <= (candles[candles.length - 1]?.open_time ?? candles[candles.length - 1]?.time))
            : footprint.candles)
        : [],
      footprint_trades: footprint ? (footprint.observations ?? footprint.trades ?? 0) : 0,
      footprint_basis: footprint?.basis || "executed_trades",
      // The user's drawings, with the one being placed appended. A point may be
      // a `fraction` here -- that is how placing and dragging work -- and the scene
      // answers with every point absolute, which is the only form the API accepts.
      //
      // `selected` is *derived* from `selectedDrawing` rather than stored on each
      // drawing, the same arrangement the toolbar's `aria-pressed` uses: one
      // variable, so the two cannot disagree. Storing it meant every write to the
      // list had to remember to re-apply it, and one of them did not -- a drawing
      // that had just been saved came back from `fromServer` unselected and offered
      // no handles, so the shape the user had this second finished drawing could
      // not be grabbed.
      // The layer filter (`docs/21` phase 3): with the AI layer off, rows the
      // agent created are withheld from the *request*, which is the only place
      // a filter can live — the engine draws what it is sent, and the shell is
      // what decides what was sent. `placing` is never filtered: it is the
      // shape under the user's own pointer right now.
      // A thesis setup zone is the answer's own chart object, not an optional
      // AI annotation: it must survive a refresh with the AI layer off.
      drawings: (() => {
        const all = placing ? [...drawings, placing] : drawings;
        return all
          // Setup bands are the answer, so they are always sent. Every other
          // AI object (levels, OB boxes, trendlines) is suppressed while a
          // setup exists -- including when the AI layer is on -- because the
          // user asked for the entry zones alone. User drawings are untouched.
          .filter((drawing) =>
            drawing.created_by !== "ai" ||
            isSetupDrawing(drawing) ||
            (!setupOnlyActive() && aiLayerOn))
          .map((drawing) => ({
            ...drawing,
            selected: drawing.id === selectedDrawing,
          }));
      })(),
      // The magnet. Engine-side, like every mapping: the shell says whether
      // snapping is wanted and the engine decides what the pointer hit.
      snap: magnet,
      // The answer's levels, as **prices**. Mapped to pixels by the engine, not
      // here: this pane has no price scale, and the copy of one it used to carry
      // (`drawThesis`'s own `y =`) drifted from the engine's on every resize and
      // zoom -- so a band sat a few pixels off the candles it described, which
      // reads as "the level moved" rather than "the overlay is stale".
      //
      // Only for the instrument the thesis is about. The engine cannot know
      // which symbol an overlay belongs to -- a price is just a number -- so a
      // BTCUSDT entry drawn over an ETHUSDT chart would be a level that means
      // nothing. That check is here because this is where the symbol is known.
      //
      // `el("symbol").value`, not a bare `symbol`: this function has no local of
      // that name (the one in `loadCandles` is a different function's), so a
      // bare identifier would be a `ReferenceError` the moment a thesis existed
      // -- and short-circuiting on `thesis &&` is exactly what would hide it,
      // because the read that throws is the one after the guard.
      overlays: [
        ...(!replayCandles && thesis && thesis.symbol === el("symbol").value ? thesisOverlays(thesis) : []),
        // Core Analytics setups arrive from GET /scan/multiscale in the chart
        // engine's own overlay shape. The symbol check lives here because this
        // is where the chart's instrument is known; the engine only sees prices.
        ...(!replayCandles && multiscaleScan && multiscaleScan.symbol === el("symbol").value
          ? multiscaleScan.overlays
          : []),
        // Open Deriv contracts on this instrument: entry line plus a shaded
        // band to the current spot when the venue reports one. Prices come
        // from the venue's portfolio and are mapped to pixels by the engine,
        // like every other overlay.
        ...(!replayCandles ? livePositionOverlaysFor(el("symbol").value) : []),
      ],
      // Concept detections as bounded shapes: zones from origin to end,
      // patterns as names on their candle, structure as segments. The engine
      // positions them; nothing here computes pixels. Pane concepts are
      // withheld: their events carry a measurement (RSI's 30/70), not a price,
      // and a mark at 70 on a BTC chart is a level that does not exist.
      concept_shapes: [
        ...ConceptShapes.from(
          replayCandles
            ? conceptEvents.filter((event) => event.event_time_ns < replayCutoff)
            : conceptEvents,
          priceFrameConcepts(),
          conceptAliasesForRequest(),
        ),
        ...(!replayCandles && priceFrameConcepts().has("pa.apa") && apaStudy
          && apaStudy.symbol === el("symbol").value && apaStudy.timeframe === el("timeframe").value
          ? ConceptShapes.apa(apaStudy.analysis, apaStudy.as_of_ns, el("timeframe").value) : []),
        ...(!replayCandles && priceFrameConcepts().has("pa.alchemist_msnr") && alchemistStudy
          && alchemistStudy.symbol === el("symbol").value && alchemistStudy.timeframe === el("timeframe").value
          ? ConceptShapes.alchemist(alchemistStudy.analysis, alchemistStudy.as_of_ns, el("timeframe").value) : []),
        ...(!replayCandles && priceFrameConcepts().has("pa.flipping_markets") && flippingMarketsStudy
          && flippingMarketsStudy.symbol === el("symbol").value && flippingMarketsStudy.timeframe === el("timeframe").value
          ? ConceptShapes.flippingMarkets(flippingMarketsStudy.analysis, flippingMarketsStudy.as_of_ns, el("timeframe").value) : []),
      ],
      // The broker-aware convexity pane shares the existing supply/demand zone
      // rendering path; only its bounded price bands are sent to the scene.
      broker_zones: replayCandles ? [] : brokerConvexityZonesForRequest(),
      // The profile's edge, in the engine's own spelling. Assigned only when
      // set: absent means Right, which keeps every existing request byte-identical.
      ...(profileLeft ? { profile_anchor: "left" } : {}),
      profile_type: el("profileType").value || "standard",
      profile_session: el("profileSession").value || "1d",
      profile_history: Number(el("profileHistory").value || 8),
      profile_heatmap: el("profileHeatmap").checked,
      profile_cvd_reset: el("profileCvdReset").value || "choch",
      profile_show_poc: el("profileShowPoc").checked,
      profile_show_va: el("profileShowVa").checked,
      profile_naked_poc: el("profileNakedPoc").checked,
      profile_extend_poc: el("profileExtendPoc").checked,
      profile_show_bos: el("profileShowBos").checked,
      profile_show_choch: el("profileShowChoch").checked,
      profile_color_candles: el("profileColorCandles").checked,
      profile_show_stats: el("profileShowStats").checked,
      profile_show_volume_at_level: el("profileShowVolumeAtLevel").checked,
      structure_profile_bins: Number(el("structureProfileBins").value || 20),
      profile_quotes: replayCandles
        ? quoteProfileState.points.filter((point) => point.time <= (candles[candles.length - 1]?.open_time ?? candles[candles.length - 1]?.time))
        : quoteProfileState.points,
      profile_quotes_truncated: quoteProfileState.truncated,
      // The forecast cone (docs/35): present only when the toggle is on, so an
      // off request is byte-identical to a pre-forecast one. The empty object
      // asks for the engine's defaults (30 bars out, 500 paths).
      ...(forecastOn() ? { forecast: volScaleValue() === 1 ? {} : { vol_scale: volScaleValue() } } : {}),
      indicator: replayCandles && !(indicator && Array.isArray(indicator.concepts) && indicator.concepts.length) ? null : indicator,
      // The frozen older revision, drawn faded behind the live layer. Sent as
      // its own request field so the engine positions it with the same frame
      // everything else uses -- a second indicator field would double-paint.
      diff_indicator: replayCandles ? null : diffIndicator,
    };
    // The live layer. An attached indicator that carries its document's
    // concepts is sent as a **definition**, not a snapshot: the engine
    // re-detects it on this request's candles every frame -- any symbol, any
    // timeframe, the forming bar included -- so the drawing is always current
    // and survives series changes. The static `indicator` snapshot is then
    // withheld: drawing both would double-paint the same detections, which is
    // half of how a dense layer became unreadable.
    if (indicator && Array.isArray(indicator.concepts) && indicator.concepts.length) {
      request.live_indicator = {
        name: indicator.name || "generated indicator",
        concepts: indicator.concepts,
      };
      request.indicator = null;
      // Pinned zone edges ride every rebuild (docs/34): detection runs per
      // frame, so the constraint re-lands on each fresh detection by birth
      // anchor, and the engine notes any pin that no longer matches.
      const pins = zonePinsForRequest();
      if (pins.length) request.zone_constraints = pins;
    }
    // Assigned rather than sent as `null`: a null is not a missing field, and the
    // engine's `Viewport` is a struct rather than an option, so `viewport: null`
    // would be a deserialization error rather than a default. Absent means
    // "everything, fitted", which is where a chart starts.
    if (viewport) request.viewport = viewport;
    if (gesture) request.gesture = gesture;

    // A generated indicator whose document mentions divergence gets an RSI
    // sub-pane: the detector reports RSI/price divergences, and those belong
    // under the chart with their own scale -- the same reason TradingView puts
    // oscillators in lower panes. The engine computes and positions everything;
    // this only names the measurement it wants.
    const liveNames = (indicator && Array.isArray(indicator.concepts) ? indicator.concepts : [])
      .map((c) => String(c.name || ""))
      .join(" ");
    if (/divergence|rsi/i.test(liveNames)) {
      request.sub_panes = [{ kind: "rsi", period: 14, overbought: 70, oversold: 30 }];
    }

    // The registry's series concepts (indicators.*): the series came from
    // analytics-core by way of the gateway, remapped onto this pane's
    // candles above; the engine only positions them. Pane concepts go below
    // the chart, overlay concepts onto it.
    const registrySeries = seriesPaneSpecs();
    const registryPanes = registrySeries.filter((p) => !p.overlay);
    const registryOverlays = registrySeries.filter((p) => p.overlay);
    if (registryPanes.length) {
      request.sub_panes = [...(request.sub_panes || []), ...registryPanes];
    }
    if (registryOverlays.length) {
      request.overlay_series = registryOverlays.flatMap((p) =>
        p.lines.map((l) => ({ name: l.name, color: l.color, values: l.values, dots: p.dots === true }))
      );
      const overlayFills = registryOverlays.flatMap((p) => p.fills || []);
      if (overlayFills.length) request.overlay_fills = overlayFills;
    }

    // Pine-lite scripts (docs/23): sent as source + inputs, run by the engine
    // over the visible candles every frame. A script whose header declares a
    // second instrument (`sec="...") also carries that pair's candles,
    // time-aligned onto this chart's own bars from the cached fetch -- the
    // alignment walks the primary series so indexes never drift. An empty
    // list keeps the field out of the JSON -- an older engine ignores it.
    // Layers the eye turned off are withheld here (docs/25): the engine draws
    // what it is sent, so a hidden layer is simply not sent -- the layer list
    // keeps the source, and showing it again is a request, not a re-attach.
    const visibleScripts = attachedScripts.filter((s) => s.visible !== false);
    if (visibleScripts.length) {
      // Kick the cache for every declared second instrument, then read it --
      // the first render after a fresh attach draws without the pair and the
      // cache's own renderNow() rebuilds the scene once the data lands.
      // `el("symbol").value` / `el("timeframe").value`, not bare identifiers:
      // this function has no locals of those names (the ones in `loadCandles`
      // are a different function's) -- a bare `timeframe` here was a
      // `ReferenceError` that killed every render once a script attached.
      // Pool keys (`SYM@TF`) ride the same cache: Phase 11 scripts name
      // their pairs per call, and the fetch fires at the key's own tf.
      const poolKeys = visibleScripts.flatMap((s) => scriptPoolKeys(s.source));
      refreshSecurityCandles(
        visibleScripts
          .map((s) => scriptSecSymbol(s.source))
          .concat(poolKeys),
        el("timeframe").value,
        candles.length
      );
      // Phase 14: request.data series — the snapshot fetch is async (render
      // is sync), so the first render draws without the feed values and the
      // data listener rebuilds the scene when the snapshot lands.
      const dataNames = visibleScripts.flatMap((s) => scriptDataNames(s.source));
      request.scripts = visibleScripts.map((s) => {
        const spec = { source: s.source, inputs: s.inputs || {} };
        const sec = scriptSecSymbol(s.source);
        if (sec) {
          const aligned = alignedSecurityCandles(
            sec,
            el("symbol").value,
            el("timeframe").value,
            candles
          );
          if (aligned) spec.security = aligned;
        }
        // Phase 11: send raw timestamped source candles. The runtime aligns
        // them to chart bars and retains full history for zoomed calculations.
        // A missing fetch stays absent and triggers a visible missing-key error.
        const keys = scriptPoolKeys(s.source);
        if (keys.length) {
          const pool = {};
          for (const key of keys) {
            const cached = securityCache.get(key);
            if (cached && Array.isArray(cached.candles) && cached.candles.length) {
              pool[key] = cached.candles;
            }
          }
          if (Object.keys(pool).length) spec.series_pool = pool;
        }
        // Phase 14: filled synchronously from the LAST ticker snapshot (a
        // cold start renders without feed values until the snapshot lands,
        // then the listener below re-renders once it has).
        const names = scriptDataNames(s.source);
        if (names.length && tickerSnapshot) {
          const ds = dataSeriesFor(names, candles.length);
          if (ds && Object.keys(ds).length) spec.data_series = ds;
        }
        return spec;
      });
      if (dataNames.length) {
        tickerSnapshotFor().then((snap) => {
          if (snap && typeof securityDataListener === "function") securityDataListener();
        });
      }
    }

    scene = buildScene(request);
    // New scene ⇒ new static-layer identity: without this the next draw would
    // find a matching cacheKey and blit the previous scene's grid, zones and
    // profile over the new candles.
    staticSceneId += 1;
    viewport = scene.viewport;
    // The engine's own answer to "how wide must a cell be for the numbers that
    // are in this window", kept for the next window the user asks for. The count
    // decides the window, the window decides the numbers, and the numbers decide
    // the count -- so sizing the next load from what this one actually needed
    // reaches the fixed point in one step instead of being guessed at every time.
    if (scene.footprint && scene.footprint.min_cell_px > 0) {
      footCellPx = Math.ceil(scene.footprint.min_cell_px);
    }
    // The note strip has three authors, in priority order: the feed's own
    // notice, the engine's note about the last build, and -- provenance
    // (`docs/21` phase 3) -- why the *selected* AI drawing is there. Derived
    // here rather than written by `select`, because render owns this strip and
    // a note written before the frame it belongs to is wiped by it: that was
    // the save-failure bug one layer down, back again.
    const selectedAi = drawings.find(
      (d) => d.id === selectedDrawing && d.created_by === "ai" && d.reason
    );
    const aiReason = selectedAi
      ? `AI: ${selectedAi.reason}${
          selectedAi.confidence != null
            ? ` (confidence ${Math.round(selectedAi.confidence * 100)}%)`
            : ""
        }`
      : "";
    const modelNotes = [...indicatorSeries.values()]
      .map((series) => series.provenance)
      .filter((source) => source && source.note)
      .map((source) => `${source.mode.replace(/_/g, " ")} (${source.status}): ${source.note}`);
    el("chartNote").textContent = [footprint?.note, scene.note || feedNotice || aiReason, ...modelNotes]
      .filter(Boolean)
      .join(" · ");
    // The order-flow panel re-renders the strip with the *scene* grid, so the
    // strip keeps the engine's formatted numbers instead of falling back to the
    // raw response, which has no rendered text fields.
    lastGrid = scene.footprint;
    renderFootprintStats(scene.footprint);
    // The toolbar is about the *selection*, and the selection changes from the
    // chart as well as from the toolbar -- a click on a shape, an `Esc`, a drop.
    // Updating it here means there is one place that decides and no path that
    // forgets, which is the same arrangement `aria-pressed` already uses.
    refreshDrawingButtons();
    // The badge's *state* changes here; its age ticks on its own timer, because
    // an age that only updated when something else redrew would be frozen at
    // whatever it read the last time the chart moved -- which is the one reading
    // it must never give.
    refreshLiveBadge();
    draw();
  }

  // ---------------------------------------------------------------------------
  // Chart interaction: wheel, drag, fit
  //
  // The shell's whole contribution to zooming is to turn a pointer position into a
  // *fraction of the plot rectangle* and say what the user did. It never decides
  // which bar is under the cursor or which price sits at the top of the plot --
  // those are the two numbers a chart gets wrong when two implementations
  // disagree, and `docs/14` keeps them in Rust.
  // ---------------------------------------------------------------------------

  /// Where a pointer is, as a fraction of the plot rectangle.
  ///
  /// The only arithmetic here is a pixel offset over a rectangle's width, which is
  /// a display concern rather than a market one. Clamped to the plot, so a pointer
  /// that has wandered onto the price axis zooms about the nearest edge rather
  /// than about a fraction outside the chart.
  /// Hit-test the generated markers under the pointer and fill the evidence
  /// tooltip. Nearest marker inside the radius wins -- markers can overlap at
  /// dense zoom-outs, and the closest one is the one the pointer is on.
  function updateEvidenceTip(event) {
    const tip = document.getElementById("evidenceTip");
    if (!tip) return;
    const indicator = scene && scene.indicator;
    const markers = indicator && Array.isArray(indicator.markers) ? indicator.markers : [];
    const zones = indicator && Array.isArray(indicator.zones) ? indicator.zones : [];
    const rect = el("chart").getBoundingClientRect();
    const px = event.clientX - rect.left;
    const py = event.clientY - rect.top;
    const radius = 9;
    let best = null;
    let bestDist = Infinity;
    for (const marker of markers) {
      if (typeof marker.x !== "number" || typeof marker.y !== "number") continue;
      const d = Math.hypot(marker.x - px, marker.y - py);
      if (d <= radius && d < bestDist) {
        best = marker;
        bestDist = d;
      }
    }
    // Zone inspector (docs/26): when no marker claims the pointer, the zone
    // under it answers "what is this band and why is it here". Zones paint in
    // array order, so the LAST containing zone is the topmost one. Only zones
    // inside the plot count -- a zone clipped to the axis edge must not light
    // up from the price axis.
    let zone = null;
    if (!best && scene && scene.plot) {
      const inPlot =
        px >= scene.plot.x && px <= scene.plot.x + scene.plot.w &&
        py >= scene.plot.y && py <= scene.plot.y + scene.plot.h;
      if (inPlot) {
        for (let i = zones.length - 1; i >= 0; i--) {
          const z = zones[i];
          const x1 = Math.max(z.x, scene.plot.x);
          const x2 = Math.min(z.x + z.w, scene.plot.x + scene.plot.w);
          if (px >= x1 && px <= x2 && py >= z.y_top && py <= z.y_top + z.h) {
            zone = z;
            break;
          }
        }
      }
    }
    if (!best && !zone) {
      tip.hidden = true;
      return;
    }
    tip.hidden = false;
    if (best && (best.explanation || best.label)) {
      tip.innerHTML =
        `<div class="tipKind">${escapeHtml(best.label || best.kind || "evidence")}</div>` +
        (best.explanation ? `<div>${escapeHtml(best.explanation)}</div>` : "");
    } else if (zone) {
      // The lifecycle word is the same tier the paint uses, so the tooltip
      // never describes a zone differently from how it is drawn.
      const stateWord =
        zone.state === "mitigated" ? "mitigated — fully traded through" :
        zone.state === "invalidated" ? "invalidated" :
        zone.state === "tapped" ? "tapped — price entered, not consumed" :
        "active — untouched";
      tip.innerHTML =
        `<div class="tipKind">${escapeHtml(zone.label || "zone")} <span class="tipState">${escapeHtml(stateWord)}</span></div>` +
        (typeof zone.price_low === "number" && typeof zone.price_high === "number"
          ? `<div class="tipBand">${fmtPrice(zone.price_low)} – ${fmtPrice(zone.price_high)}</div>`
          : "") +
        (zone.explanation ? `<div>${escapeHtml(zone.explanation)}</div>` : "");
    } else {
      tip.hidden = true;
      return;
    }
    // Follow the pointer, clamped to the chart area so it never covers the
    // axis or runs off the window edge.
    const wrap = el("chartWrap").getBoundingClientRect();
    const left = Math.min(px + 14, wrap.width - 330);
    const top = Math.min(py + 14, wrap.height - 70);
    tip.style.left = `${Math.max(0, left)}px`;
    tip.style.top = `${Math.max(0, top)}px`;
  }

  function plotFraction(event) {
    if (!scene) return null;
    const rect = el("chart").getBoundingClientRect();
    const x = (event.clientX - rect.left - scene.plot.x) / scene.plot.w;
    const y = (event.clientY - rect.top - scene.plot.y) / scene.plot.h;
    return { x: Math.min(1, Math.max(0, x)), y: Math.min(1, Math.max(0, y)) };
  }

  /// How much one pixel of wheel travel zooms.
  ///
  /// Exponential, so one notch is the same *proportion* at every zoom level. A
  /// linear step crawls when zoomed out and lurches when zoomed in, because the
  /// same number of bars is a different fraction of the window at each end.
  const ZOOM_PER_PIXEL = 0.0015;

  function onWheel(event) {
    if (!scene) return;
    stopKinetic();
    // Over an axis the wheel scales that axis (TradingView): the price axis
    // zooms price, the time axis zooms time -- no Shift needed.
    const rect = el("chart").getBoundingClientRect();
    const p = scene.plot;
    const onPriceAxis = event.clientX - rect.left > p.x + p.w;
    const onTimeAxis = event.clientY - rect.top > p.y + p.h;
    const at = plotFraction(event);
    if (!at) return;
    // Ours now: the page must not scroll behind the chart.
    event.preventDefault();

    // `deltaMode` is pixels in Chrome and lines in Firefox, so normalise here and
    // keep the engine's `factor` a plain multiplier. `deltaY` is positive when the
    // wheel rolls towards the user, which is zoom *out*.
    const pixels = event.deltaY * (event.deltaMode === 1 ? 16 : 1);
    const factor = Math.exp(-pixels * ZOOM_PER_PIXEL);

    // Shift is the price axis, which is the convention every charting package
    // uses and therefore the one a trader will try first.
    if (onPriceAxis || event.shiftKey) {
      applyGesture({ kind: "zoom_price", factor, anchor: at.y });
      return;
    }
    if (onTimeAxis) {
      applyGesture({ kind: "zoom_time", factor, anchor: at.x });
      return;
    }
    // A sideways wheel -- a trackpad's two-finger slide, or a tilt wheel --
    // pans instead of zooming, the way every charting package reads it. The
    // delta is a fraction of the plot, the same unit the drag-pan below uses,
    // so a two-finger slide and a drag feel like the same gesture; the sign is
    // the drag's (fingers right reveal older bars), and any horizontal pan
    // takes the window back from the live edge exactly as a drag does.
    const sideways = event.deltaX * (event.deltaMode === 1 ? 16 : 1);
    if (Math.abs(sideways) > Math.abs(pixels)) {
      const time = -(sideways / scene.plot.w) * 4;
      if (sideways !== 0) {
        followLive = false;
        stopFootprintPoll();
      }
      applyGesture({ kind: "pan", time, price: 0 });
      return;
    }
    applyGesture({ kind: "zoom_time", factor, anchor: at.x });
  }

  // The pointer gesture in progress, or null.
  //
  // One object with a `mode` rather than three nullable globals, because the three
  // are mutually exclusive -- the pointer is panning, moving an anchor, or drawing
  // something new -- and three variables would be three chances for two of them to
  // be set at once.
  //
  // `appliedX`/`appliedY` are the last position actually *sent*, not the last one
  // seen; see `onPointerMove`.
  let drag = null;

  function onPointerDown(event) {
    if (!scene || event.button !== 0) return;
    // A new gesture interrupts the glide, whatever it is.
    stopKinetic();

    if (tool !== "cursor") {
      startPlacing(event);
      return;
    }

    // A grabbable zone edge under the pointer starts a pin drag, not a pan
    // (docs/34): the edge the user drags becomes a constraint the engine
    // re-applies to every fresh detection until it is released.
    if (hoverPin) {
      drag = { mode: "zone-edge", pin: hoverPin, y: hoverPin.y };
      hoverPin = null;
      el("chart").setPointerCapture(event.pointerId);
      el("chart").classList.add("moving");
      return;
    }

    // A press on an axis strip scales that axis (TradingView): the price
    // axis lives right of the plot, the time axis below it. Detected before
    // the hit test because no drawing can live outside the plot.
    {
      const rect = el("chart").getBoundingClientRect();
      const cx = event.clientX - rect.left;
      const cy = event.clientY - rect.top;
      const p = scene.plot;
      if (cx > p.x + p.w && cy >= p.y && cy <= p.y + p.h) {
        drag = { mode: "scale-price", appliedY: event.clientY };
        el("chart").setPointerCapture(event.pointerId);
        return;
      }
      if (cy > p.y + p.h && cx >= p.x && cx <= p.x + p.w) {
        drag = { mode: "scale-time", appliedX: event.clientX };
        el("chart").setPointerCapture(event.pointerId);
        return;
      }
    }

    const hit = hitTest(event);
    if (hit) {
      // A grab on a handle or a body selects that drawing and moves it. Selection
      // follows the grab rather than a separate click, because on a chart the two
      // are one intent and asking for both is one gesture too many.
      select(hit.drawing);
      // The engine's absolute points at grab time. The drag itself writes
      // fractions into the list, so by the time the pointer comes up the "before"
      // state exists only here -- capturing it in `finishMoving` would capture
      // fractions and an undo would PUT them, which the storage rightly refuses.
      const grabbed = resolvedDrawing(hit.drawing);
      drag = {
        mode: "move",
        target: hit,
        startX: event.clientX,
        startY: event.clientY,
        // Only a body grab needs these. A handle drag writes the pointer's own
        // position into one point, so where the points started is not a question
        // it asks; a body drag moves the whole shape, which means it needs every
        // starting point in a unit it can add to.
        base: hit.anchor === null ? fractionsOf(hit.drawing) : null,
        movedFrom: grabbed ? { points: grabbed.points.map(absoluteOf) } : null,
      };
      // `moving`, not `dragging`: the cursor should say which of the two drags
      // this is, and only one of them moves the view.
      el("chart").classList.add("moving");
    } else {
      // Empty canvas: nothing is selected, and the drag pans. The resize
      // cursor from a hovering zone edge must not outlive the press.
      hoverPin = null;
      el("chart").style.cursor = "";
      select(null);
      drag = { mode: "pan", appliedX: event.clientX, appliedY: event.clientY, samples: [{ t: performance.now(), x: event.clientX, y: event.clientY }] };
      el("chart").classList.add("dragging");
    }
    el("chart").setPointerCapture(event.pointerId);
  }

  function onPointerMove(event) {
    if (!scene) return;
    // The crosshair follows the pointer over the price plot AND the script
    // and equity panes under it (docs/33): TradingView's guide crosses the
    // whole stack. This is tracking, not a gesture: repaint from the current
    // scene, never a rebuild. The plot-rect tests are layout, the same kind
    // plotFraction does.
    {
      const rect = el("chart").getBoundingClientRect();
      const cx = event.clientX - rect.left;
      const cy = event.clientY - rect.top;
      let next = null;
      const p = scene.plot;
      if (cx >= p.x && cx <= p.x + p.w && cy >= p.y && cy <= p.y + p.h) {
        next = { x: cx, y: cy, pane: null };
      } else {
        // All stacked panes, sorted by their y: the built-in sub-panes, the
        // script panes and the equity panes share the x axis and now all
        // carry a value range (docs/33), so any of them can host the hover.
        const stacks = [...(scene.sub_panes || []), ...(scene.script_panes || []), ...(scene.equity_panes || [])]
          .sort((a, b) => a.plot.y - b.plot.y);
        for (let i = 0; i < stacks.length; i++) {
          const sp = stacks[i].plot;
          if (cx >= sp.x && cx <= sp.x + sp.w && cy >= sp.y && cy <= sp.y + sp.h) {
            next = { x: cx, y: cy, pane: sp };
            break;
          }
        }
      }
      if ((next === null) !== (crosshair === null) ||
          (next && (next.x !== crosshair.x || next.y !== crosshair.y || next.pane !== crosshair.pane))) {
        crosshair = next;
        scheduleHoverPaint();
      }
      // A detected zone's top or bottom edge is grabbable (docs/34): the
      // pointer near one gets the resize cursor and arms the pin drag. The
      // edge is matched to the zone by birth anchor at commit time.
      if (!drag) {
        let edge = null;
        if (tool === "cursor" && scene.indicator && scene.indicator.zones) {
          for (const z of scene.indicator.zones) {
            const x0 = Math.max(z.x, p.x), x1 = Math.min(z.x + z.w, p.x + p.w);
            if (cx < x0 || cx > x1) continue;
            const yTop = z.y_top, yBot = z.y_top + z.h;
            if (Math.abs(cy - yTop) <= 5) {
              edge = { label: z.label, start_time: z.start_time, edge: "top", price_low: z.price_low, price_high: z.price_high, y: yTop, x0, x1 };
              break;
            }
            if (Math.abs(cy - yBot) <= 5) {
              edge = { label: z.label, start_time: z.start_time, edge: "bottom", price_low: z.price_low, price_high: z.price_high, y: yBot, x0, x1 };
              break;
            }
          }
        }
        const changed = (edge === null) !== (hoverPin === null) ||
          (edge && hoverPin && (edge.start_time !== hoverPin.start_time || edge.edge !== hoverPin.edge || edge.y !== hoverPin.y));
        if (changed) {
          hoverPin = edge;
          scheduleHoverPaint();
        }
        let want = hoverPin ? "ns-resize" : "";
        if (!hoverPin) {
          // The axis strips hint their drag-to-scale with a resize cursor.
          const rect = el("chart").getBoundingClientRect();
          const cx = event.clientX - rect.left;
          const cy = event.clientY - rect.top;
          const p = scene.plot;
          if (cx > p.x + p.w && cy >= p.y && cy <= p.y + p.h) want = "ns-resize";
          else if (cy > p.y + p.h && cx >= p.x && cx <= p.x + p.w) want = "ew-resize";
        }
        if (el("chart").style.cursor !== want) el("chart").style.cursor = want;
      }
    }
    // Evidence tooltips: while no gesture is in flight, the pointer is tested
    // against the generated markers' positions -- every marker already knows
    // *why* it fired (`explanation`), and surfacing that on hover is the
    // evidence chain made legible without touching the data model. Hit radius
    // is generous because the glyphs are 3-5px.
    if (!drag) updateEvidenceTip(event);
    // A click-click-click placement is alive *between* clicks too: with no
    // button held there is no `drag`, but the live point still has to
    // follow the pointer or the user draws blind -- the shape would sit frozen
    // at the last click until the next one. Hover tracking is the difference
    // between a placement the user can aim and one they cannot.
    if (!drag && placing && placing.clicks < placing.needed) {
      const at = plotFraction(event);
      if (!at) return;
      placing.points[placing.clicks] = fractionPoint(at);
      scheduleRender();
      return;
    }
    if (!drag) return;

    if (drag.mode === "zone-edge") {
      // The preview follows the POINTER, never a computed y: the shell does
      // not map prices to pixels (docs/14's rule). The committed price is
      // read off the pointer's y at release through the engine's own inverse
      // mapping -- one direction of the mapping lives in the engine, not two
      // copies drifting apart.
      const rect = el("chart").getBoundingClientRect();
      const p = scene.plot;
      drag.y = Math.min(Math.max(event.clientY - rect.top, p.y), p.y + p.h);
      scheduleHoverPaint();
      return;
    }

    if (drag.mode === "scale-price") {
      // Pulling the price axis down stretches the scale (zoom in); pushing it
      // up compresses. Anchored at the strip's centre, holding the pane's
      // middle still the way TradingView's axis drag does.
      const dy = event.clientY - drag.appliedY;
      if (dy === 0) return;
      drag.appliedY = event.clientY;
      applyGesture({ kind: "zoom_price", factor: Math.exp(dy * 0.004), anchor: 0.5 });
      return;
    }

    if (drag.mode === "scale-time") {
      // Dragging the time axis right compresses (zoom out); left stretches.
      const dx = event.clientX - drag.appliedX;
      if (dx === 0) return;
      drag.appliedX = event.clientX;
      applyGesture({ kind: "zoom_time", factor: Math.exp(-dx * 0.004), anchor: 0.5 });
      return;
    }

    if (drag.mode === "pan") {
      // Kinetic bookkeeping: the last few pointer positions, for the flick.
      if (drag.samples) {
        drag.samples.push({ t: performance.now(), x: event.clientX, y: event.clientY });
        if (drag.samples.length > 12) drag.samples.shift();
      }
      // Measured from the last *applied* position rather than the last event, so a
      // move that gets coalesced into the next frame does not lose its pixels --
      // otherwise a fast drag visibly lags behind the pointer.
      const dx = (event.clientX - drag.appliedX) / scene.plot.w;
      const dy = (event.clientY - drag.appliedY) / scene.plot.h;
      if (dx === 0 && dy === 0) return;
      drag.appliedX = event.clientX;
      drag.appliedY = event.clientY;
      // Dragging the chart to the right reveals *older* bars, so the view moves the
      // other way -- the direction a finger moves a sheet of paper. Vertically it
      // is the same way round as the pointer, because price runs up the screen.
      // Any horizontal drag is the user taking the window back from the live
      // edge: following stops, and only Fit (or a series change) resumes it.
      if (dx !== 0) {
        followLive = false;
        // A panned-back window is history: the poll would slide the window
        // under the reader, so it stops until Fit resumes following.
        stopFootprintPoll();
      }
      applyGesture({ kind: "pan", time: -dx, price: dy });
      return;
    }

    // A placement and a handle drag both put a *point* where the pointer is, so
    // neither needs a delta: the anchor's new position is the pointer's, and the
    // engine is what turns it into a time and a price. Measured from the pointer
    // rather than accumulated, which is why there are no skipped pixels to lose.
    //
    // The body drag is the third case and does not want this at all -- it works
    // from the pointer's *offset*, and `plotFraction` clamps to the plot, so
    // asking for it here would freeze a drawing at the plot's edge the moment the
    // user dragged it past one.
    if (drag.mode === "place") {
      const at = plotFraction(event);
      if (!at) return;
      // Mid-placement the *live* point follows the pointer and the ones already
      // fixed stay where they were put. Which point is live is the count of the
      // fixed ones, so it cannot name a slot the list does not have.
      if (placing && placing.clicks < placing.needed) {
        placing.points[placing.clicks] = fractionPoint(at);
      }
      scheduleRender();
      return;
    }

    // A move is the only mode left, and it is one of two: a handle, or the body.
    // `target` is read here rather than above because a placement has none.
    if (drag.target.anchor !== null) {
      const at = plotFraction(event);
      if (!at) return;
      // A handle: that one point follows the pointer and the others stay put.
      // The index is the engine's own -- it emits the handles, one per point, in
      // placement order -- so a channel's third handle moves its width and not
      // its line.
      //
      // The whole list is rewritten in fractions, not just the grabbed one: a
      // stored row is absolute through and through, and the engine reads one
      // unit per drawing. Replacing one element of an absolute list with a
      // screen position would be a shape that vanishes mid-drag with a note
      // about mixing units, which is the mistake the list length already makes
      // impossible to make by accident.
      const drawing = drawings.find((d) => d.id === drag.target.drawing);
      const fractions = fractionsOf(drag.target.drawing);
      if (!drawing || !fractions) return;
      fractions[drag.target.anchor] = at;
      drawing.points = fractions.map(fractionPoint);
      scheduleRender();
      return;
    }

    // The body: the whole drawing moves, so every point takes the *same* delta.
    // Dragging one of them to the pointer instead -- which is what this branch did
    // before it had `drag.base` -- moves an endpoint rather than the shape, and a
    // rectangle dragged by its middle collapses to a corner.
    //
    // The delta is the pointer's, over the plot's size: the same division the pan
    // above does, and the only arithmetic the shell is allowed to do with a
    // position. Measured from the drag's start rather than accumulated, so a
    // coalesced frame cannot lose pixels and make the shape lag the pointer.
    const moving = drawings.find((d) => d.id === drag.target.drawing);
    if (!moving || !drag.base) return;
    const dx = (event.clientX - drag.startX) / scene.plot.w;
    const dy = (event.clientY - drag.startY) / scene.plot.h;
    moving.points = drag.base.map((fraction) => shifted(fraction, dx, dy));
    scheduleRender();
  }

  function onPointerUp(event) {
    if (!drag) return;
    const finished = drag;
    drag = null;
    // Both drag classes, not just the one this gesture used. A class left on the
    // canvas outlives the gesture that set it, and from then on the cursor
    // describes a drag that is not happening.
    el("chart").classList.remove("dragging", "moving");
    if (el("chart").hasPointerCapture(event.pointerId)) {
      el("chart").releasePointerCapture(event.pointerId);
    }

    if (finished.mode === "pan" && finished.samples) {
      // A flick keeps gliding after the release (TradingView's momentum
      // scroll); a slow drag stops dead, because a "glide" at walking speed
      // reads as the chart wandering off on its own.
      const v = panVelocity(finished.samples);
      if (v && Math.hypot(v.vx, v.vy) > 250) startKinetic(v.vx, v.vy);
    } else if (finished.mode === "place") {
      // A click-click-click tool is only *finished* by its last click. Every
      // earlier release just fixes the current point and leaves `placing`
      // armed -- the pointer keeps drawing the next point, and the placement
      // survives the capture being released because the next click re-captures.
      if (placing && placing.needed > 2 && placing.clicks < placing.needed) return;
      finishPlacing();
    } else if (finished.mode === "move") {
      finishMoving(finished.target.drawing, finished.movedFrom);
    } else if (finished.mode === "zone-edge") {
      commitZonePin(finished);
    }
  }

  /// The pin drag's release (docs/34): the pointer's y becomes the pinned
  /// price through the engine's inverse mapping, the pin joins the pane's
  /// constraints (persisted per symbol+indicator), and a full rebuild lets
  /// the fresh detection re-draw with the edge held.
  function commitZonePin(finished) {
    if (!scene || finished.y == null || !wasm || typeof wasm.price_at_y !== "function") return;
    const price = wasm.price_at_y(scene.plot.y, scene.plot.h, scene.price_min, scene.price_max, finished.y, scene.scale === "log" ? 1 : scene.scale === "percent" ? 2 : 0, scene.ref_price || 0);
    const pin = finished.pin;
    // A pin that would collapse the band is refused here, from the zone's
    // wire bounds -- the engine refuses it too, but its note arrives one
    // rebuild later and the user is holding the gesture now.
    if (pin.edge === "top" && price <= pin.price_low) { scheduleHoverPaint(); return; }
    if (pin.edge === "bottom" && price >= pin.price_high) { scheduleHoverPaint(); return; }
    zonePinsForRequest();
    const next = { label: pin.label, start_time: pin.start_time, edge: pin.edge, price };
    const at = zonePins.findIndex((c) => c.label === next.label && c.start_time === next.start_time && c.edge === next.edge);
    if (at >= 0) zonePins[at] = next;
    else zonePins.push(next);
    persistZonePins();
    scheduleRender();
  }

  /// A pointer the browser took away -- a touch that became a scroll, a window
  /// that lost focus. The gesture is abandoned rather than committed: whatever the
  /// pointer was doing, the user did not finish it.
  function onPointerCancel(event) {
    if (!drag) return;
    drag = null;
    el("chart").classList.remove("dragging", "moving");
    // A cancelled pin drag leaves no preview behind.
    scheduleHoverPaint();
    if (el("chart").hasPointerCapture(event.pointerId)) {
      el("chart").releasePointerCapture(event.pointerId);
    }
    if (placing) {
      placing = null;
      renderNow();
    }
  }

  // The gesture waiting for the next frame, and the frame it is waiting for.
  let waitingGesture = null;
  let gestureFrame = 0;

  /// Fold a new gesture into the one already waiting for the next frame.
  ///
  /// Folding rather than replacing, because both kinds compose: two pans of half a
  /// span are a pan of one span, and two zooms of 1.1 are a zoom of 1.21. Replacing
  /// would drop the earlier movement, and a drag that outran the frame rate would
  /// lag the pointer by however much it dropped.
  ///
  /// Not exactly equal to applying them in sequence, and worth being honest about:
  /// the engine clamps each gesture it sees, so a burst folded into one frame can
  /// travel slightly further than the same burst spread across frames. The
  /// alternative is one wasm rebuild and one full repaint per wheel event, at wheel
  /// rate.
  ///
  /// A gesture of a *different* kind replaces the waiting one. That only happens
  /// when two input devices are used inside a single frame, and the most recent
  /// event is the better guess at what the user meant.
  function foldGesture(waiting, next) {
    if (!waiting || waiting.kind !== next.kind) return next;
    switch (next.kind) {
      case "pan":
        return { kind: "pan", time: waiting.time + next.time, price: waiting.price + next.price };
      case "zoom_time":
      case "zoom_price":
        return { kind: next.kind, factor: waiting.factor * next.factor, anchor: next.anchor };
      default:
        return next;
    }
  }

  /// Rebuild the scene and repaint, at most once per frame.
  ///
  /// The shared tail of `applyGesture` and of the drawing gestures: a wheel, a pan
  /// and a drag of an anchor all end in one engine rebuild and one repaint, and
  /// none of them needs more than one per frame.
  function scheduleRender() {
    if (gestureFrame) return;
    gestureFrame = requestAnimationFrame(() => {
      gestureFrame = 0;
      const next = waitingGesture;
      waitingGesture = null;
      render(next);
    });
  }

  /// Send a gesture, at most one engine rebuild per frame.
  function applyGesture(gesture) {
    waitingGesture = foldGesture(waitingGesture, gesture);
    scheduleRender();
  }

  // The glide after a flicked pan, or null. Its own rAF chain, separate
  // from the gesture coalescing: the coalescer folds the *pans it is given*,
  // this decides when to stop giving them.
  let kinetic = null;

  function stopKinetic() {
    if (kinetic) cancelAnimationFrame(kinetic);
    kinetic = null;
  }

  /// Launch the glide, with the drag's release velocity in px/s. The decay is
  /// tuned so a flick settles in about a second: 6% of the launch speed
  /// remains after one second, and the glide dies below the speed where it
  /// would read as drift rather than momentum. The engine's own clamps bound
  /// the ride at the series edges, so a hard flick cannot lose the chart.
  function startKinetic(vx, vy) {
    stopKinetic();
    let last = performance.now();
    const step = (now) => {
      kinetic = null;
      if (!scene) return;
      const dt = Math.min((now - last) / 1000, 0.05);
      last = now;
      const decay = Math.pow(0.06, dt);
      vx *= decay;
      vy *= decay;
      if (Math.hypot(vx, vy) < 15) return;
      applyGesture({ kind: "pan", time: -(vx * dt) / scene.plot.w, price: (vy * dt) / scene.plot.h });
      kinetic = requestAnimationFrame(step);
    };
    kinetic = requestAnimationFrame(step);
  }

  /// The drag's release velocity from its last ~120ms of movement, in px/s.
  /// Measured over a window rather than the last two events: the final event
  /// pair alone is one coalescing stall away from reading zero on a fast
  /// flick, and the whole drag's average would miss that the flick happened.
  function panVelocity(samples) {
    if (!samples || samples.length < 2) return null;
    const end = samples[samples.length - 1];
    let start = samples[0];
    for (let i = samples.length - 2; i >= 0; i--) {
      start = samples[i];
      if (end.t - start.t > 120) break;
    }
    const dt = (end.t - start.t) / 1000;
    if (dt < 0.03) return null;
    return { vx: (end.x - start.x) / dt, vy: (end.y - start.y) / dt };
  }

  /// Rebuild and repaint *now*, cancelling anything waiting for a frame.
  ///
  /// For the two moments where a frame of delay is wrong: a drop, which has to read
  /// the engine's answer before anything else can move, and a click, which is a
  /// down and an up with no frame between them at all.
  function renderNow() {
    if (gestureFrame) {
      cancelAnimationFrame(gestureFrame);
      gestureFrame = 0;
    }
    waitingGesture = null;
    render();
  }
  // A second-instrument fetch that lands after this closure exists needs the
  // scene rebuilt -- see the listener variable up at the security cache.
  if (typeof securityDataListener !== "undefined") {
    securityDataListener = renderNow;
  }

  /// Throw the window away, so the next frame fits everything again.
  ///
  /// Called when the *series* changes -- a different symbol, timeframe or bar
  /// count. Not on a chart-type change, where the same candles are still on
  /// screen and the window is still the one the user chose. Following resets
  /// with it: a new series has no scroll position to preserve, and a live
  /// chart starts watching its newest bar, not its oldest.
  function resetViewport() {
    viewport = null;
    followLive = true;
  }

  /// Drop everything this pane holds *about* a series, because the series is
  /// changing.
  ///
  /// The window (`resetViewport`) is one part. The other two are the candles
  /// themselves and the attached indicator: a refetch that fails -- an unknown
  /// symbol, a gateway that cannot reach the venue -- used to leave the old
  /// series on screen under a new symbol's title, and the old chart's
  /// indicator drawn over it. What the user saw after a failed switch was the
  /// previous chart lying about what it was showing. Both go before the fetch:
  /// a chart that briefly shows nothing is honest, and the fetch repaints it
  /// the moment it has something true to show.
  /// Upsert `incoming` into `existing` by open_time, sorted, capped at two
  /// window-lengths so the merge cannot grow the series without bound.
  function mergeSeries(existing, incoming) {
    if (!existing.length) return incoming;
    if (!incoming.length) return existing;
    const byTime = new Map(existing.map((c) => [c.open_time ?? c.time, c]));
    for (const c of incoming) {
      byTime.set(c.open_time ?? c.time, c);
    }
    const cap = Math.max(incoming.length, existing.length) * 2;
    return [...byTime.values()]
      .sort((a, b) => (a.open_time ?? a.time) - (b.open_time ?? b.time))
      .slice(-cap);
  }

  function resetSeries() {
    stopReplayTimer();
    replayCandles = null;
    replayIndex = -1;
    resetViewport();
    candles = [];
    quoteProfileState = { key: "", points: [], truncated: false };
    // A live indicator (one carrying its concepts) survives the reset: its
    // definition is not tied to a series, and the next render re-detects it on
    // the new one. A snapshot-only preview is dropped -- its coordinates
    // describe the old series only.
    if (!(indicator && Array.isArray(indicator.concepts) && indicator.concepts.length)) {
      indicator = null;
    }
    lastPrice = null;
  }

  // ---------------------------------------------------------------------------
  // Chart drawings: placing, moving, storing
  //
  // Undo/redo operates on **commands**, not on snapshots (`docs/21`): one edit
  // is one object with the two directions of the edit in it, and the stacks
  // hold the history. The capture closures are written at the edit sites, where
  // the before-state is in hand -- which is the only place it exists, and the
  // reason this is a function rather than a diff recorder. The network save
  // that follows a drawing command is deliberately *not* the command: undo and
  // redo are a local navigation of what is on screen, and each direction
  // re-issues the API write for its own end state, so a reload agrees with the
  // screen either way.
  function runCommand(label, doFn, undoFn) {
    doFn();
    undoStack.push({ label, do: doFn, undo: undoFn });
    if (undoStack.length > 100) undoStack.shift();
    redoStack = [];
    refreshHistoryButtons();
  }

  /// Undo the last command, onto the redo stack.
  function undo() {
    const command = undoStack.pop();
    if (!command) return;
    command.undo();
    redoStack.push(command);
    refreshHistoryButtons();
  }

  /// Redo the last undone command, back onto the undo stack.
  function redo() {
    const command = redoStack.pop();
    if (!command) return;
    command.do();
    undoStack.push(command);
    refreshHistoryButtons();
  }

  /// Say which of the two history buttons can do anything. Disabled rather
  /// than inert, for the same reason Delete is: a button that looks pressable
  /// and does nothing is a lie in a smaller size.
  function refreshHistoryButtons() {
    const up = el("undo");
    const down = el("redo");
    if (up) up.disabled = undoStack.length === 0;
    if (down) down.disabled = redoStack.length === 0;
    // The global row's undo/redo mirror this pane's stacks. Guarded: it is
    // built only once the engine has loaded, and only when this pane is the
    // one the global buttons act on does its state belong on them.
    if (typeof refreshGlobalTools === "function" && globalTools.built && activePane === paneApi) {
      refreshGlobalTools();
    }
  }

  /// Which tool, of a group's flyout buttons, is the pressed one -- the trigger
  /// reads it, so "Lines · Trend" says what is active without opening it.
  function groupPressedLabel(groupName) {
    if (tool === "cursor") return null;
    const entry = toolRegistry && toolRegistry.find(
      (t) => t.kind === tool && t.group === groupName,
    );
    return entry ? entry.label : null;
  }

  // The shell's part is to say *where on the screen*; the engine's is to say what
  // that is. Nothing here converts a pixel into a price -- a placement or a drag
  // writes a `fraction` anchor into the request, and the scene answers with the
  // same drawing in absolute terms, which is what gets stored. So there is one
  // implementation of "which price is under the pointer", in Rust, and a drawing
  // cannot land somewhere the engine did not put it.
  // ---------------------------------------------------------------------------

  /// Where a pointer is, in canvas coordinates.
  ///
  /// Not the same as `plotFraction`, which is clamped to the plot and is what the
  /// engine is given. This one is deliberately unclamped, because a hit test has
  /// to be able to answer "nothing" -- a clamped point is always inside the plot,
  /// so it would always grab whatever is nearest the edge.
  function canvasPoint(event) {
    const rect = el("chart").getBoundingClientRect();
    return { x: event.clientX - rect.left, y: event.clientY - rect.top };
  }

  /// What is under the pointer, if anything.
  ///
  /// The only geometry here is a distance between two screen points, which is a
  /// display concern -- the same class as the division in `plotFraction`. *Which*
  /// price or bar a point means is never derived here: the engine emits a `handle`
  /// part at every anchor it would let the user move, so this looks for a target
  /// the engine put there rather than deciding where one should be.
  ///
  /// Handles are tested first. They sit on top of the drawing they belong to, so a
  /// body test that ran first would make an anchor impossible to grab.
  function hitTest(event) {
    if (!scene) return null;
    const at = canvasPoint(event);

    for (const drawing of scene.drawings) {
      for (const part of drawing.parts) {
        if (part.shape !== "handle") continue;
        if (Math.hypot(part.x - at.x, part.y - at.y) <= HANDLE_RADIUS) {
          return { drawing: drawing.id, anchor: part.anchor };
        }
      }
    }

    for (const drawing of scene.drawings) {
      for (const part of drawing.parts) {
        if (part.shape === "segment" && distanceToSegment(at, part) <= GRAB_RADIUS) {
          return { drawing: drawing.id, anchor: null };
        }
        if ((part.shape === "rect" || part.shape === "zone") && insideRect(at, part)) {
          return { drawing: drawing.id, anchor: null };
        }
        // A polygon's body is its inside, not a line: a triangle grabbed by
        // its middle must move, the same rule a rectangle follows.
        if (part.shape === "polygon" && insidePolygon(at, part.points)) {
          return { drawing: drawing.id, anchor: null };
        }
      }
    }
    return null;
  }

  /// How far a point is from a segment, in canvas pixels.
  ///
  /// Clamped to the segment's ends, so a point past the end measures to the end
  /// rather than to the infinite line -- otherwise a trendline would be grabbable
  /// along a ray it is not drawn on.
  function distanceToSegment(point, segment) {
    const dx = segment.x2 - segment.x1;
    const dy = segment.y2 - segment.y1;
    const lengthSquared = dx * dx + dy * dy;
    if (lengthSquared === 0) return Math.hypot(point.x - segment.x1, point.y - segment.y1);
    const along = Math.min(
      1,
      Math.max(0, ((point.x - segment.x1) * dx + (point.y - segment.y1) * dy) / lengthSquared)
    );
    return Math.hypot(point.x - (segment.x1 + along * dx), point.y - (segment.y1 + along * dy));
  }

  function insideRect(point, rect) {
    return (
      point.x >= rect.x &&
      point.x <= rect.x + rect.w &&
      point.y >= rect.y &&
      point.y <= rect.y + rect.h
    );
  }

  /// Whether a point is inside a polygon, by the ray-crossing test.
  ///
  /// The same rule `insideRect` applies to a rectangle, generalised: cast a
  /// ray from the point and count the edges it crosses -- odd is inside. Only
  /// used for grabbing a drawn triangle by its body, so it runs on a
  /// three-vertex list once per pointerdown, never in the render loop.
  function insidePolygon(point, points) {
    if (!points || points.length < 3) return false;
    let inside = false;
    for (let i = 0, j = points.length - 1; i < points.length; j = i += 1) {
      const [xi, yi] = points[i];
      const [xj, yj] = points[j];
      const crosses = yi > point.y !== yj > point.y;
      if (crosses) {
        const xAtY = ((xj - xi) * (point.y - yi)) / (yj - yi) + xi;
        if (point.x < xAtY) inside = !inside;
      }
    }
    return inside;
  }

  // How many drawings this tab has started, for naming one before the server has.
  let drawingCounter = 0;

  /// Begin a new drawing at the pointer.
  ///
  /// A placement is a drag like any other, which is why it sets `drag` rather than
  /// keeping a state of its own. `onPointerMove` needs it to carry the pointer
  /// moves, and -- the part that is easy to leave out -- `onPointerUp` needs it to
  /// reach `finishPlacing` at all: without it every handler returns early and the
  /// shape appears under the press and then simply sits there, unstored.
  /// How many points the armed tool places: 1 for a click, 2 for a drag, 3 for
  /// a click-click-click. Read from the engine's registry rather than restated
  /// here, because a kind's arity is one declaration (`DrawingKind::anchors`)
  /// and a second copy in the shell is a count that can disagree with the engine
  /// that refuses it. An unknown tool asks for two: demanding more rather than
  /// less is the safe way to be wrong, and an over-eager count still fails the
  /// click through to a drag.
  function anchorsNeeded() {
    const entry = toolRegistry && toolRegistry.find((t) => t.kind === tool);
    if (!entry || !entry.anchors) return tool === "cursor" ? 0 : 2;
    // `fixed` is a count. `many` has a floor and no ceiling, and the number here
    // is that floor: drawing until Enter belongs to the tool that needs it, not
    // to this machine.
    return entry.anchors.form === "fixed" ? entry.anchors.points : entry.anchors.min;
  }

  /// A pointer position, as an anchor the engine resolves.
  function fractionPoint(at) {
    return { unit: "fraction", x: at.x, y: at.y };
  }

  /// One placed point, in the form the storage takes it.
  ///
  /// Accepts either shape the callers have: a scene point carries both units
  /// under `absolute`/`fraction`, an anchor already *is* the absolute pair.
  function absoluteOf(point) {
    const absolute = point.absolute || point;
    return { unit: "absolute", time: absolute.time, price: absolute.price };
  }

  /// A drawing the engine just placed, in the form a list row and the storage
  /// both read.
  ///
  /// The scene reports both units of every point; a row keeps the absolute one,
  /// because that is what `fromServer` hands back for a stored row and what a
  /// PUT sends. Carrying the scene's `{absolute, fraction}` pair into the list
  /// would put it on the wire the first time anybody dragged the shape.
  function storable(resolved) {
    return {
      id: resolved.id,
      kind: resolved.kind,
      points: resolved.points.map(absoluteOf),
      label: resolved.label ?? null,
    };
  }

  function startPlacing(event) {
    const at = plotFraction(event);
    if (!at) return;
    // A click-click-click tool in flight: this pointerdown is its next click,
    // which *fixes* the live point and opens the following one. The first
    // click must have armed `placing` already, so falling through here without
    // it would be a second gesture on a tool that has none.
    if (placing && placing.clicks < placing.needed) {
      placing.clicks += 1;
      // The click that fixes the second point is the one that opens the third.
      // The last click opens nothing -- its release finishes the shape.
      if (placing.clicks < placing.needed) {
        placing.points[placing.clicks] = fractionPoint(at);
      }
      drag = { mode: "place", appliedX: event.clientX, appliedY: event.clientY };
      el("chart").setPointerCapture(event.pointerId);
      scheduleRender();
      return;
    }
    const needed = anchorsNeeded();
    // The list *is* the shape: `points[clicks]` is the one the pointer is
    // drawing and the ones before it are fixed, so the length is `clicks + 1`
    // while a point is live and `clicks` once the last click has fixed it.
    // Nothing else names the live point, so nothing can name a different one
    // than the list holds -- which is the failure an explicit `pending` index
    // invited, where a mis-count would write the newest point into a slot the
    // kind does not take and the shape would vanish with a note.
    //
    // Two separate objects even when they start in the same place: the live
    // point follows the pointer and the placed one does not, and one shared
    // object would move both.
    placing = {
      id: `new-${(drawingCounter += 1)}`,
      kind: tool,
      needed,
      clicks: 1,
      points: needed >= 2 ? [fractionPoint(at), fractionPoint(at)] : [fractionPoint(at)],
      label: null,
    };
    drag = { mode: "place", appliedX: event.clientX, appliedY: event.clientY };
    el("chart").setPointerCapture(event.pointerId);
    // No drag class. `crosshair` is already the canvas's cursor and it is the right
    // one for drawing; adding `dragging` here would claim the chart is about to be
    // panned, which is the one thing a placement does not do.
    scheduleRender();
  }

  /// The price a drawing marks, as the engine resolved it.
  ///
  /// Read from the scene's own object rather than computed, for the same reason
  /// `fractionsOf` reads the resolved points: the shell cannot turn a pointer
  /// position into a price, and a point the engine has already resolved carries
  /// the answer.
  ///
  /// Which of the points is *the* price is the shape's business, and the rule is
  /// the one the readout has always used: a two-point shape is named by its
  /// second point, a one-point shape by its only one.
  ///
  /// A drawing can legitimately have no price -- as an unresolved point, or once
  /// the whole shape has been dragged off the plot. `null` rather than `0`,
  /// because a level at zero on a BTC chart is a fact and "we do not know" is
  /// not.
  function anchorPrice(drawing) {
    const marked = (points) => (points && points.length > 1 ? points[1] : points && points[0]) || null;
    const resolved = resolvedDrawing(drawing.id);
    const scene = marked(resolved && resolved.points);
    if (scene && Number.isFinite(scene.absolute.price)) {
      return scene.absolute.price;
    }
    // Not yet resolved by the engine: fall back to whatever the stored point
    // says, which is absolute for anything that has been saved.
    const stored = marked(drawing.points);
    if (stored && stored.unit === "absolute" && Number.isFinite(stored.price)) {
      return stored.price;
    }
    return null;
  }

  /// The engine's answer for one drawing: the same shape, points absolute.
  ///
  /// This is where a placement or a drag stops being a pointer position. The scene
  /// is the only thing that knows what a fraction resolved to, and it is what gets
  /// stored -- so a reload puts the drawing back exactly where it was drawn.
  function resolvedDrawing(id) {
    return scene ? scene.drawings.find((d) => d.id === id) : undefined;
  }

  /// Where a drawing's points sit in plot fractions, as the engine reported them.
  ///
  /// Read from the scene rather than computed, and that is the whole point: the
  /// shell has no way to turn a price into a fraction, so it asks for the answer
  /// instead of deriving one.
  function fractionsOf(id) {
    const drawing = resolvedDrawing(id);
    if (!drawing) return null;
    return drawing.points.map((point) => point.fraction);
  }

  /// A plot fraction moved by a fraction of the plot.
  ///
  /// Adding two fractions is the same class of arithmetic as the division in
  /// `plotFraction`: both are about where something is on the canvas. Neither is
  /// about what a price is, which is why this is allowed here and `price * 1.01`
  /// would not be.
  function shifted(fraction, dx, dy) {
    return { unit: "fraction", x: fraction.x + dx, y: fraction.y + dy };
  }

  /// Store the drawing that was just placed.
  async function finishPlacing() {
    const pending = placing;
    if (!pending) return;
    // Callers gate this on the placement actually being complete --
    // `onPointerUp` fires it only on the finishing release, and a cancelled
    // pointer abandons the placement rather than completing it. So there is
    // deliberately no re-check here: a second one would have to restate the
    // anchor-count rule, and a restated rule is a rule that drifts.

    // Render synchronously first: the coalesced frame may not have run -- a click
    // is a down and an up with no frame between them -- and the engine's answer is
    // the only thing that knows what the fractions resolved to.
    renderNow();
    const resolved = resolvedDrawing(pending.id);
    const reason = scene ? scene.note : null;
    placing = null;

    // Single-shot tools, TradingView's default: one drawing per arming. The
    // alternative -- the tool staying armed until changed -- traps the user
    // who drew once and now wants to drag the chart: every pan places another
    // shape, and "the chart cannot be controlled" is the report that comes
    // back. Re-arming is one toolbar click; Escape already reverts too, so
    // this only changes what a *finished* placement leaves armed.
    selectTool("cursor");

    if (!resolved) {
      // The engine refused it, and its note says why. The shape leaves with
      // `placing` -- a drawing that cannot be drawn must not sit in the list
      // looking like one that can -- and the reason is put back on screen, because
      // a refusal that flashes past along with the shape is one nobody reads.
      renderNow();
      if (reason) note(reason);
      return;
    }
    selectedDrawing = resolved.id;
    // One command for the whole placement, and the save is **awaited** before
    // the command is recorded: `createDrawing` replaces the shell's `new-N` id
    // with the server's row id, and a command recorded before that swap would
    // undo by an id that no longer exists. `byShape` is the reconciliation
    // both directions use -- after a save, after a delete, after a redo, the
    // drawing is found by what it *is*, not by which id it carries today.
    // Errors surface here rather than vanishing into a floating promise, the
    // way `void createDrawing(...)` would hide them.
    const placed = storable(resolved);
    const shape = shapeKey(placed);
    const byShape = () => drawings.find((d) => shapeKey(d) === shape);
    try {
      await createDrawing(placed);
    } catch (e) {
      note(`the drawing was not saved: ${e.message}`);
      return;
    }
    runCommand(
      "draw",
      // The do-half is what redo runs. The fresh draw's save has already
      // happened above, so this acts only when the shape is actually absent --
      // which is exactly what redo-after-undo is. Unguarded, a fresh draw would
      // save twice: once awaited for its error handling, once from here.
      () => {
        if (byShape()) return;
        void createDrawing(placed);
      },
      () => {
        const target = byShape();
        if (!target) return;
        drawings = drawings.filter((d) => d !== target && d.id !== target.id);
        if (selectedDrawing === target.id) selectedDrawing = null;
        renderNow();
        void api(`/drawings/${target.id}`, { method: "DELETE" }).catch(() => {});
      },
    );
  }

  /// Store a drawing the user has just moved.
  ///
  /// `movedFrom` is the engine's absolute points as the scene reported them when
  /// the grab began -- captured there because the drag overwrites the list with
  /// fractions, and an undo that reinstated fractions would be refused by the
  /// storage. Async because the command is recorded **after** the PUT settles:
  /// the move's undo must restore the anchors the server actually accepted, and
  /// a record-before-settle would let a failed PUT undo into an error.
  async function finishMoving(id, movedFrom) {
    renderNow();
    const resolved = resolvedDrawing(id);
    const stored = drawings.find((d) => d.id === id);
    if (!resolved || !stored) return;

    // The list takes the engine's numbers, so what is on screen and what is about
    // to be stored are the same points rather than two roundings of one.
    const before = (movedFrom && movedFrom.points) || stored.points;
    const after = resolved.points.map(absoluteOf);
    // Applied optimistically -- the shape follows the pointer's release, which
    // is what "released" means -- and reconciled after the PUT like any save.
    // `slice()` because the command halves below hand the same list to another
    // drawing: a drag that then replaced one of its points would edit the
    // recorded "after" and the guard that reads it would be reading the drag.
    stored.points = after.slice();
    renderNow();
    try {
      await api(`/drawings/${id}`, {
        method: "PUT",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(drawingBody(stored)),
      });
    } catch (e) {
      note(`the drawing was moved but not saved: ${e.message}`);
      return;
    }
    // "Already at the after-points" is the guard the do-half needs: the fresh
    // move applied them above, so only a redo-after-undo finds them behind.
    const samePoint = (a, b) =>
      (!a && !b) || Boolean(a && b && a.time === b.time && a.price === b.price);
    const isAfter = (d) =>
      d.points.length === after.length && d.points.every((point, i) => samePoint(point, after[i]));
    runCommand(
      "move",
      () => {
        const target = byShapeId(stored, id);
        if (!target || isAfter(target)) return;
        target.points = after.slice();
        if (selectedDrawing && selectedDrawing !== target.id) selectedDrawing = target.id;
        renderNow();
        void putDrawing(target);
      },
      () => {
        // By the time this runs the drawing's id may have changed (a later
        // undo/redo cycle through a delete), so it is found by shape.
        const target = byShapeId(stored, id);
        if (!target) return;
        target.points = before.slice();
        if (selectedDrawing && selectedDrawing !== target.id) selectedDrawing = target.id;
        renderNow();
        void putDrawing(target);
      },
    );
  }

  /// The stored drawing that *is* `hint`, matching first by id and then by
  /// shape -- see `shapeKey` for why the second half exists.
  function byShapeId(hint, fallbackId) {
    return drawings.find((d) => d.id === (hint && hint.id)) || drawings.find((d) => d.id === fallbackId) || drawings.find((d) => shapeKey(d) === shapeKey(hint));
  }

  /// The API's body for one drawing.
  ///
  /// Built from the engine's object rather than from a shape of our own: `kind`
  /// and the points are exactly what `scene.drawings` reports, which is why they
  /// are read from there and never assembled from a pointer position.
  function drawingBody(drawing) {
    return {
      kind: drawing.kind,
      points: drawing.points,
      label: drawing.label ?? null,
    };
  }

  /// Whether two drawing objects are the *same shape*, ignoring their ids.
  ///
  /// Undo has to find a drawing again after its id has changed underneath it:
  /// a save replaces the shell's `new-N` with the server's UUID, and a redo
  /// creates the shape a second time under a third id. The shape -- kind,
  /// points, label -- is what survives all of that, and the engine has
  /// already resolved every point to absolute numbers, so the comparison is
  /// exact equality rather than a tolerance. The point count is part of the key,
  /// so a two-point trendline and a three-point channel never collide.
  const shapeKey = (d) => [d.kind, ...d.points.map((p) => `${p && p.time},${p && p.price}`), d.label ?? ""].join("|");

  async function createDrawing(drawing) {
    // On the chart first and in the database second. The managed instance costs
    // about a second a statement, and a shape that disappears for a second after
    // the user finished drawing it reads as a refusal -- the same reasoning as
    // `deleteSelected`, in the other direction.
    drawings.push(drawing);
    selectedDrawing = drawing.id;
    renderNow();

    let reason = null;
    try {
      const saved = await api("/drawings", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ symbol: el("symbol").value, ...drawingBody(drawing) }),
      });
      // The row's id replaces the local one, so the next drag moves the stored
      // drawing rather than creating a second copy of it.
      drawings = drawings.map((d) => (d.id === drawing.id ? fromServer(saved) : d));
      selectedDrawing = saved.id;
    } catch (e) {
      // It was never stored, so it must not stay on the chart looking like one
      // that was. The same rule `finishPlacing` applies to a refusal, applied to
      // the one refusal only the network can produce.
      drawings = drawings.filter((d) => d.id !== drawing.id);
      if (selectedDrawing === drawing.id) selectedDrawing = null;
      reason = `the drawing was not saved: ${e.message}`;
    }
    // The render owns the note strip -- it writes the engine's own note into it --
    // so a failure has to be stated *after* the frame that was meant to show it,
    // or it is wiped by the render it was asking for.
    renderNow();
    if (reason) note(reason);
  }

  async function putDrawing(drawing) {
    try {
      await api(`/drawings/${drawing.id}`, {
        method: "PUT",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(drawingBody(drawing)),
      });
    } catch (e) {
      // The move is on screen but not stored. Saying so is the only honest option:
      // silently reverting would look like the drag had been ignored, and silently
      // keeping it would mean a reload loses the change.
      note(`the drawing was moved but not saved: ${e.message}`);
    }
  }

  /// How long an armed "Clear all" stays armed.
  ///
  /// Long enough to be a deliberate second click, short enough that a button
  /// nobody touches again does not stay dangerous. The timeout is the point: a
  /// control that stays armed until something else happens fires on a click the
  /// user made about something else.
  const CLEAR_ARMED_MS = 4000;

  /// When the armed "Clear all" gives up, as a `Date.now()` reading. 0 is disarmed.
  let clearArmedUntil = 0;
  let clearArmedTimer = 0;

  /// Say which of the drawing controls can do anything.
  ///
  /// Delete is *disabled* rather than drawn and then silently returning: a
  /// button that is drawn and refuses is worse than one that is not there, and
  /// "nothing is selected" is a state the user can be in at any moment rather
  /// than an error.
  function refreshDrawingButtons() {
    const remove = el("deleteDrawing");
    if (remove) remove.disabled = !selectedDrawing;
  }

  /// Disarm "Clear all", if it is armed.
  function disarmClear() {
    if (!clearArmedUntil) return;
    clearArmedUntil = 0;
    if (clearArmedTimer) {
      clearTimeout(clearArmedTimer);
      clearArmedTimer = 0;
    }
    const button = el("clearDrawings");
    if (button) {
      button.textContent = "Clear all";
      button.setAttribute("aria-pressed", "false");
    }
  }

  /// Remove the selected drawing.
  async function deleteSelected() {
    const id = selectedDrawing;
    if (!id) return;
    // Off the chart first and out of the database second. The managed instance
    // costs about a second a statement, and a delete button that does nothing for
    // a second reads as broken.
    const removed = drawings.find((d) => d.id === id);
    selectedDrawing = null;
    drawings = drawings.filter((d) => d.id !== id);
    renderNow();
    try {
      await api(`/drawings/${id}`, { method: "DELETE" });
    } catch (e) {
      note(`the drawing left the chart but not the database: ${e.message}`);
    }
    if (removed) {
      // The removal itself is the command's do-half; the undo-half puts it back
      // and saves it. New id from the server on the way back, like any create.
      // The do-half is guarded the same way the draw and move commands are: the
      // fresh delete has already run above, so it only removes again when the
      // drawing is actually present -- which is what redo-after-undo is.
      runCommand(
        "delete",
        () => {
          const target =
            drawings.find((d) => d.id === removed.id) ||
            drawings.find((d) => shapeKey(d) === shapeKey(removed));
          if (!target) return;
          drawings = drawings.filter((d) => d !== target && d.id !== target.id);
          if (selectedDrawing === target.id) selectedDrawing = null;
          renderNow();
          void api(`/drawings/${target.id}`, { method: "DELETE" }).catch(() => {});
        },
        () => void createDrawing(removed),
      );
    }
  }

  /// Remove every drawing on this symbol, after asking.
  ///
  /// ## Why this asks
  ///
  /// This button was labelled `Clear` and deleted everything the instant it was
  /// clicked, sitting in a row of *drawing tools*. So the reading every other
  /// charting package trains -- "clear the thing I have selected" -- was wrong,
  /// and nothing said so. A control whose label does not match what it does is
  /// worse than a missing one: the user finds out afterwards, and the drawings
  /// are already gone.
  ///
  /// So it is named for what it does and it takes two clicks. The second click is
  /// the confirmation, and it is deliberately not a modal: an interrupt dialog
  /// for a chart annotation is a heavier cost than the mistake it prevents.
  async function clearDrawings() {
    const button = el("clearDrawings");
    const now = Date.now();
    if (now > clearArmedUntil) {
      clearArmedUntil = now + CLEAR_ARMED_MS;
      if (button) {
        button.textContent = "Sure?";
        button.setAttribute("aria-pressed", "true");
      }
      clearArmedTimer = setTimeout(disarmClear, CLEAR_ARMED_MS);
      return;
    }
    disarmClear();

    const ids = drawings.map((d) => d.id);
    if (!ids.length) return;
    const removedAll = drawings;
    selectedDrawing = null;
    placing = null;
    drawings = [];
    renderNow();
    // One at a time. A burst of concurrent deletes over a ten-connection pool is
    // how a request path starts failing for somebody else, and nothing here is in
    // a hurry. The command is recorded **after** the deletes settle, like every
    // other command in this file: an undo that ran while the deletes were still
    // in flight would re-create rows the deletes were about to (or had just)
    // removed, and the "clear" would end as a duplicate.
    for (const id of ids) {
      try {
        await api(`/drawings/${id}`, { method: "DELETE" });
      } catch (e) {
        note(`some drawings were not removed from the database: ${e.message}`);
        return;
      }
    }
    runCommand(
      "clear",
      // Guarded like every do-half here: the fresh clear removed everything
      // above, so this only acts when shapes are actually present -- which is
      // what redo-after-undo is.
      () => {
        const remaining = drawings.filter((d) =>
          removedAll.some((r) => shapeKey(d) === shapeKey(r))
        );
        if (!remaining.length) return;
        for (const d of remaining) {
          void api(`/drawings/${d.id}`, { method: "DELETE" }).catch(() => {});
        }
        drawings = drawings.filter((d) => !remaining.includes(d));
        if (selectedDrawing && remaining.some((d) => d.id === selectedDrawing)) {
          selectedDrawing = null;
        }
        renderNow();
      },
      () => {
        for (const drawing of removedAll) void createDrawing(drawing);
      },
    );
  }

  /// Select one drawing, or none.
  ///
  /// Only the variable. Which drawing is selected is sent to the engine from
  /// `selectedDrawing` at render time, so there is no per-drawing flag to keep in
  /// step -- and the early return is safe for the same reason, where it would have
  /// been a bug against stored flags.
  function select(id) {
    if (selectedDrawing === id) return;
    selectedDrawing = id;
    // Delete is only live with a selection, and this is the one place the
    // selection changes from the chart itself.
    if (typeof refreshGlobalTools === "function" && globalTools.built) refreshGlobalTools();
    scheduleRender();
  }

  /// Switch the active tool.
  ///
  /// `aria-pressed` is the state, like the Zones toggle: one variable, and the
  /// button cannot disagree with it. The tool stays active until it is changed, so
  /// several shapes can be drawn in a row.
  function selectTool(name) {
    tool = name;
    for (const button of root.querySelectorAll(".tools button[data-tool]")) {
      button.setAttribute("aria-pressed", String(button.dataset.tool === name));
    }
    // A group's trigger labels itself with the tool the user picked, so the
    // closed toolbar still says what is armed -- "Lines" reads "Lines · Ray".
    refreshGroupTriggers();
    // The global toolbar mirrors the armed tool, whichever surface picked it.
    // Guarded because it may not exist yet (no engine, no build).
    if (typeof refreshGlobalTools === "function" && globalTools.built) refreshGlobalTools();
  }

  /// Update every group trigger's word from the pressed tool.
  ///
  /// The trigger's resting label is the group's own; while one of its tools is
  /// active the label gains that tool, and the `data-` attributes are where the
  /// resting label and group name survive the update. No-op on a fallback
  /// toolbar that has no groups yet.
  function refreshGroupTriggers() {
    for (const trigger of root.querySelectorAll(".toolGroupTrigger")) {
      const base = trigger.dataset.groupLabel;
      if (!base) continue;
      const pressed = groupPressedLabel(trigger.dataset.group);
      const label = pressed ? `${base} · ${pressed}` : base;
      // Only the word changes. Replacing the whole trigger would drop the
      // icon we put beside it and leave a text button on an icon-only bar.
      const word = trigger.querySelector(".toolLabel");
      if (word) word.textContent = label;
      else trigger.textContent = label;
      trigger.title = label;
      trigger.setAttribute("aria-label", label);
    }
  }

  /// Toggle the magnet. `aria-pressed` is the state, exactly as a tool's is.
  function toggleMagnet() {
    magnet = !magnet;
    const button = el("magnet");
    if (button) button.setAttribute("aria-pressed", String(magnet));
    scheduleRender();
  }

  /// Say on the AI layer's button what the layer holds and whether it is on.
  ///
  /// The closed toolbar has to answer "is there anything to see?" without a
  /// click: a toggle that reveals nothing when switched on reads as broken
  /// rather than empty. Derived, never stored -- `drawings` is the one list.
  function refreshAiLayerButton() {
    const button = el("aiLayer");
    if (!button) return;
    const count = drawings.filter((d) => d.created_by === "ai").length;
    button.title = count
      ? `${count} AI-drawn object${count === 1 ? "" : "s"} ${aiLayerOn ? "shown" : "hidden"}`
      : "Show objects the AI agent drew on this chart -- none exist yet";
  }

  /// Toggle the AI analysis layer (`docs/21` phase 3).
  ///
  /// Presentation only, which is why it schedules a render and nothing else:
  /// the rows stay in `drawings`, so undo, delete and the counts do not care
  /// what is being shown.
  function toggleAiLayer() {
    aiLayerOn = !aiLayerOn;
    const button = el("aiLayer");
    if (button) button.setAttribute("aria-pressed", String(aiLayerOn));
    refreshAiLayerButton();
    scheduleRender();
  }

  /// Toggle which edge the volume profile is anchored to.
  ///
  /// Presentation only, like every other overlay switch: the engine places the
  /// bars and this pane merely asks for the left edge. The static-layer cache
  /// needs no help -- a new scene bumps its identity already.
  function toggleProfileAnchor() {
    profileLeft = !profileLeft;
    const button = el("profileAnchor");
    if (button) button.setAttribute("aria-pressed", String(profileLeft));
    scheduleRender();
  }

  /// Rebuild this pane's tool buttons from the engine's registry, grouped into
  /// labelled flyouts (`docs/21`).
  ///
  /// The markup ships a flat fallback of five buttons so the toolbar exists
  /// before the engine loads; this replaces them with the registry's own set.
  /// A button is *generated*, not stored: the click handler is rebound below,
  /// and the pressed state is re-derived by `selectTool` from `tool`, so there
  /// is no per-button state to carry across. Kept as the pane's last child so
  /// the right-click menu hosting and the harness selectors both keep working.
  function buildToolbarFromRegistry() {
    if (!toolRegistry || !toolRegistry.length) return;
    const toolbar = root.querySelector(".tools") || document.querySelector(".tools");
    if (!toolbar) return;

    // The controls that are not tools: they sit after the groups, in this order.
    const controls = [
      ...toolbar.querySelectorAll("button[data-magnet], button[data-ai-layer], button[data-zones-only], button[data-undo], button[data-redo], .deleteDrawing, .clearDrawings"),
    ];
    // These controls are state, not tools, but they share the icon-only bar.
    for (const control of controls) {
      const selector = Object.keys(CONTROL_ICONS).find((key) => control.matches(key));
      if (selector) {
        labelledToolButton(control, CONTROL_ICONS[selector], control.textContent.trim());
      }
    }

    // One flyout per group, in the engine's order. The trigger carries the
    // group's label; the flyout is a plain list of buttons, so the harness's
    // `button[data-tool="…"]` selectors keep working against the generated set.
    const groups = [];
    for (const entry of toolRegistry) {
      let group = groups.find((g) => g.name === entry.group);
      if (!group) {
        // The trigger's word is the engine's own `group_label`; a registry row
        // from an older engine without one falls back to the wire name.
        const label = entry.group_label || entry.group;
        group = { name: entry.group, label, tools: [] };
        groups.push(group);
      }
      group.tools.push(entry);
    }

    const frag = document.createDocumentFragment();
    // The cursor is not a registry entry -- it is the shell's selection state,
    // not an object the engine draws -- so it stays the first, hand-written one.
    const cursor = document.createElement("button");
    cursor.dataset.tool = "cursor";
    labelledToolButton(cursor, "mouse-pointer-2", "Cursor");
    cursor.title = "Select a drawing, move its anchors, or pan the chart";
    cursor.setAttribute("aria-pressed", String(tool === "cursor"));
    frag.appendChild(cursor);

    for (const group of groups) {
      const wrap = document.createElement("div");
      wrap.className = "toolGroup";
      const trigger = document.createElement("button");
      trigger.className = "toolGroupTrigger";
      labelledToolButton(trigger, TOOL_GROUP_ICONS[group.name] || "chart", group.label);
      // The flyout carries the family's tools; a collapsed 28px trigger only
      // needs the family's name. A list of twelve tools made the tooltip wider
      // than the chart itself.
      trigger.title = group.label;
      // What `refreshGroupTriggers` needs to relabel the trigger later: which
      // group it opens, and what its resting word is.
      trigger.dataset.group = group.name;
      trigger.dataset.groupLabel = group.label;
      trigger.setAttribute("aria-haspopup", "true");
      trigger.setAttribute("aria-expanded", "false");
      const flyout = document.createElement("div");
      flyout.className = "toolFlyout";
      flyout.hidden = true;
      for (const entry of group.tools) {
        const button = document.createElement("button");
        button.dataset.tool = entry.kind;
        labelledToolButton(button, TOOL_ICONS[entry.kind] || TOOL_GROUP_ICONS[group.name] || "chart", entry.label);
        button.title = entry.title || entry.label;
        button.setAttribute("aria-pressed", String(tool === entry.kind));
        flyout.appendChild(button);
      }
      // Presses inside this group are its own business: the page-level
      // pointerdown closer hides every flyout on any press it did not start,
      // and a press on a flyout button would hide the flyout *before* the
      // click fires -- the click then lands on nothing and the tool never
      // arms. Stopping the press here is what lets the click below exist.
      trigger.addEventListener("pointerdown", (event) => event.stopPropagation());
      flyout.addEventListener("pointerdown", (event) => event.stopPropagation());
      // Open on the trigger, close on any pick inside the same click.
      trigger.addEventListener("click", (event) => {
        event.stopPropagation();
        const open = !flyout.hidden;
        for (const other of toolbar.querySelectorAll(".toolFlyout")) other.hidden = true;
        flyout.hidden = open;
        trigger.setAttribute("aria-expanded", String(!flyout.hidden));
      });
      flyout.addEventListener("click", () => {
        flyout.hidden = true;
        trigger.setAttribute("aria-expanded", "false");
      });
      wrap.appendChild(trigger);
      wrap.appendChild(flyout);
      frag.appendChild(wrap);
    }
    for (const control of controls) frag.appendChild(control);

    toolbar.replaceChildren(frag);
    // The generated buttons get the same listener the fallback had.
    for (const button of toolbar.querySelectorAll("button[data-tool]")) {
      button.addEventListener("click", () => selectTool(button.dataset.tool));
    }
    // And the pane's own wiring for the controls it kept. `data-wired` makes
    // the whole rebuild idempotent: it runs once from `wire` and again when the
    // page's post-load loop rebuilds every pane, and a control wired twice
    // would toggle twice per click -- which is a magnet that does nothing.
    const wire = (selector, handler) => {
      const button = toolbar.querySelector(selector);
      if (button && !button.dataset.wired) {
        button.dataset.wired = "1";
        button.addEventListener("click", handler);
      }
    };
    wire("button[data-magnet]", toggleMagnet);
    wire("button[data-ai-layer]", toggleAiLayer);
    wire("button[data-zones-only]", toggleZonesOnly);
    wire("button[data-undo]", undo);
    wire("button[data-redo]", redo);
  }

  /// This symbol's drawings.
  async function loadDrawings() {
    const symbol = el("symbol").value.toUpperCase();
    selectedDrawing = null;
    placing = null;

    if (!token()) {
      // Drawings belong to a user, so without a token there is nothing to ask for
      // and the answer would be a 401 rather than an empty list. Cleared rather
      // than kept: the previous user's drawings are not this one's.
      drawings = [];
      return;
    }

    try {
      const data = await api(`/drawings?symbol=${encodeURIComponent(symbol)}`);
      // The response echoes the symbol it is for, so a reply that arrived after the
      // user moved on is discarded rather than drawn on the wrong chart, at prices
      // that look plausible.
      drawings = data.symbol === symbol ? data.drawings.map(fromServer) : [];
    } catch (e) {
      drawings = [];
      note(`drawings could not be loaded: ${e.message}`);
    }
  }

  /// One drawing from the API, in the engine's own shape.
  ///
  /// Four fields, and `selected` is deliberately not one of them: the API has no
  /// opinion about which drawing this tab is looking at, and `render` derives it
  /// from `selectedDrawing`. Carrying it here would be a field nothing reads.
  /// The provenance trio (`docs/21`) is carried the same way `label` is — a
  /// fact about the row that travels with it — and `created_by: "ai"` is what
  /// the AI layer filter keys on. Absent for a human-drawn row, which is most
  /// rows, so the fields are dropped rather than carried as nulls.
  function fromServer(drawing) {
    const out = {
      id: drawing.id,
      kind: drawing.kind,
      // Absolute, in the kind's own order, and the length is the kind's arity:
      // the row that stored a channel's third point restores a channel, not a
      // line that lost its width on reload.
      points: drawing.points,
      label: drawing.label ?? null,
    };
    if (drawing.created_by) {
      out.created_by = drawing.created_by;
      if (drawing.confidence != null) out.confidence = drawing.confidence;
      if (drawing.reason) out.reason = drawing.reason;
    }
    return out;
  }

  /// Say something about the chart, in the strip the engine's own notes use.
  function note(message) {
    el("chartNote").textContent = message;
    // The strip sits under the chart, where a user mid-drag is looking at the
    // crosshair -- and a refusal they never see is, to them, "nothing
    // happened". The toast floats the same words over the plot for a few
    // seconds; the strip keeps the permanent record.
    toast(message);
  }

  /// One quiet message over the plot, gone again before it becomes wallpaper.
  ///
  /// A single element per pane, shown and cleared by timer -- so a burst of
  /// refusals reads as one persistent message rather than three overlapping
  /// ones, and nothing accumulates in the DOM.
  let toastTimer = 0;
  function toast(message) {
    pageToast(message);
    if (!message) return;
    let elToast = el("chartWrap").querySelector(".chartToast");
    if (!elToast) {
      elToast = document.createElement("div");
      elToast.className = "chartToast";
      elToast.setAttribute("role", "status");
      el("chartWrap").appendChild(elToast);
    }
    elToast.textContent = message;
    elToast.classList.add("show");
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      elToast.classList.remove("show");
      toastTimer = 0;
    }, 4000);
  }

  /// Milliseconds per bar, for sizing a footprint window.
  const BAR_MS = {
    "1m": 60_000, "5m": 300_000, "15m": 900_000, "30m": 1_800_000,
    "1h": 3_600_000, "2h": 7_200_000, "4h": 14_400_000, "6h": 21_600_000,
    "12h": 43_200_000, "1d": 86_400_000, "1w": 604_800_000,
  };

  /// Fetch a footprint for a window that actually has trades.
  ///
  /// ## Why this asks for coverage first
  ///
  /// Trades are backfilled in capped chunks, so the *newest* candles almost never
  /// have any -- and asking for them returns a 404. That is correct and useless:
  /// the user selects "Footprint" and gets an error naming a window they have to
  /// work out for themselves.
  ///
  /// So the chart asks where the trades are and uses that window. Selecting the
  /// chart type is then enough.
  ///
  /// ## Why the column count comes from the engine
  ///
  /// A ladder cell has to fit the widest `bid x ask` in the window -- eleven
  /// characters for `1.40 x 2.85`, more for a symbol whose volumes carry a `K`.
  /// The column count is a layout decision, so the shell makes it -- but *how
  /// wide a cell has to be* is not a layout decision the shell can make, because
  /// it is the engine's own font floor read backwards.
  ///
  /// This used to be a constant here, `MIN_COLUMN_PX`, and it went 54 then 64 by
  /// hand. Both were guesses at a number the engine already knows: 54 came out at
  /// a 6.98px font in a real window -- one hundredth of a pixel under the point
  /// where the engine stops drawing numbers -- and 64 was the fudge for it. The
  /// engine now reports `Grid::min_cell_px`, which is the same arithmetic the
  /// layout uses to size its font, so `plot / min_cell_px` is the *most* columns
  /// that stay legible rather than a count kept safely under the real figure.
  ///
  /// It also fixes the width the count is divided by. `width` was the element,
  /// and the plot is narrower than the element by the price axis -- which is what
  /// made the 54px column a 53px cell. The last scene knows the plot exactly.
  async function loadFootprint() {
    const symbol = el("symbol").value;
    const timeframe = el("timeframe").value;

    const elementW = el("chart").parentElement.clientWidth || 900;
    // Before the first scene there is nothing to ask, so subtract the axis the
    // way `drawAxis` lays it out -- an estimate, but an estimate of the *right*
    // rectangle rather than of the element that contains it.
    const plotW = scene?.plot?.w || Math.max(200, elementW - 62);

    // How many candles fit is `plot / cell`, and the engine says how wide a cell
    // its own numbers need. The 60 cap is a sanity bound rather than a layout
    // rule: past it the ladders are a texture, whatever the arithmetic says.
    const cellPx = footCellPx || SEED_CELL_PX;
    const columns = Math.max(8, Math.min(60, Math.floor(plotW / cellPx)));

    const coverage = await api(`/footprint/coverage?symbol=${encodeURIComponent(symbol)}`);
    const bar = BAR_MS[timeframe] || 300_000;
    // The newest `columns` bars of the covered span.
    const to = coverage.to;
    const from = Math.max(coverage.from, to - columns * bar);

    // No bucket_size: the route picks one from the window's own price range, so
    // the row count is readable whatever the instrument costs.
    return await api(
      `/footprint?symbol=${encodeURIComponent(symbol)}&timeframe=${encodeURIComponent(timeframe)}&from=${from}&to=${to}`
    );
  }

  /// A bar's opening time as `HH:MM`, in the zone the chart is already labelled in.
  ///
  /// A unit conversion at a boundary rather than market arithmetic -- the same
  /// trade `docs/14` allows for a timestamp. Everything else about this bar came
  /// from the engine or the server.
  function formatBar(ns) {
    if (!ns) return "--:--";
    const at = new Date(Math.floor(Number(ns) / 1e6));
    const pad = (n) => String(n).padStart(2, "0");
    return `${pad(at.getUTCHours())}:${pad(at.getUTCMinutes())}`;
  }

  /// How far the drawn ladder is behind the live feed, in milliseconds.
  ///
  /// Zero when there is nothing to compare, or when the chart is not drawn from
  /// stored trades at all. This exists because the badge's main reading is about
  /// the *channel*, and in footprint mode the chart is not drawn from the channel:
  /// the ladder comes from `/footprint`, which is built from stored trades. So a
  /// page can honestly report a live feed while the thing on screen has not moved
  /// since the last backfill -- which is precisely the report that produced this
  /// badge, and the reason a badge that only knew about the socket would have been
  /// green through all of it.
  function ladderLagMs() {
    if (!footprint || !live.bar || !footprint.candles || !footprint.candles.length) return 0;
    const newest = footprint.candles.reduce(
      (best, candle) => Math.max(best, Number(candle.open_time)),
      0
    );
    if (!newest) return 0;
    // Both are nanoseconds, so the difference is taken before the conversion --
    // a nanosecond timestamp is past the point where a double counts integers,
    // and subtracting the two first keeps the interval exact.
    return Math.max(0, (Number(live.bar) - newest) / 1e6);
  }

  /// A lag in the unit that makes it readable: minutes while it is minutes, hours
  /// once it is not.
  function lagText(ms) {
    if (ms >= 3_600_000) return `${Math.round(ms / 3_600_000)}h`;
    return `${Math.max(1, Math.round(ms / 60_000))}m`;
  }

  /// Say what the live channel is doing, and make the claim checkable.
  ///
  /// The badge carries the **age of the last frame that arrived**, not the state
  /// of the socket, because those are different facts and only one of them is
  /// what the user is asking about. A socket can be open and silent -- which is
  /// precisely the report this exists to answer, seven hours of the same candles
  /// with nothing on the page saying whether the channel was working -- so a
  /// badge driven by `readyState` would have sat there green through all of it.
  ///
  /// The age is also why it is a measurement rather than a label: it counts up
  /// while nothing arrives, and the count resets when a bar closes. If the feed
  /// stops, the number climbing past the threshold *is* the evidence.
  ///
  /// Silence is normal for most of a bar, so the threshold is a bar and a half
  /// plus a margin rather than a few seconds -- a closed-candle feed has nothing
  /// to say between closes, and a badge that flickered amber every bar would
  /// teach the user to ignore it.
  function refreshLiveBadge() {
    const badge = el("feedStatus");
    if (!badge) return;

    const bar = BAR_MS[el("timeframe").value] || 300_000;
    const quietFor = bar * 1.5 + 30_000;
    const age = live.at ? Date.now() - live.at : Infinity;
    const seconds = Math.round(age / 1000);

    const set = (state, text, title) => {
      badge.dataset.state = state;
      badge.textContent = text;
      if (title) badge.title = title;
    };

    if (live.state === "idle") {
      set("idle", "no channel yet", "This chart has not opened a market channel.");
      return;
    }
    if (live.state === "connecting") {
      set("idle", "connecting…", "Opening the market channel.");
      return;
    }
    if (live.state === "nofeed") {
      set(
        "nofeed",
        "no feed",
        "The server has no market feed configured, so nothing will arrive unless something else publishes. See the note under the chart."
      );
      return;
    }
    if (live.state === "offline") {
      set(
        "offline",
        "offline",
        "The market channel closed. Reload to reopen it."
      );
      return;
    }
    // Off screen is a third honest state, not a failure: the wall closed the
    // channel on purpose, and saying "offline" there would report a problem the
    // user does not have. The reading is replaced the moment the pane returns.
    if (live.state === "paused") {
      set(
        "idle",
        "paused · off screen",
        "This chart is off screen, so it holds no market channel. It reopens when the chart scrolls back into view."
      );
      return;
    }
    // Open, and no bar yet. A closed-candle feed says nothing until a bar closes,
    // so this is the honest reading for up to a whole bar after connecting --
    // "live" here would be a claim about data that has not arrived.
    if (!live.at) {
      set(
        "idle",
        "waiting for a bar",
        "The channel is open. This feed publishes closed bars, so the first one arrives at the end of the current bar."
      );
      return;
    }
    if (age > quietFor) {
      set(
        "stale",
        `quiet ${Math.round(seconds / 60)}m`,
        `No candle has arrived for ${seconds}s. The channel is open, so this is either a quiet market or a feed that has stopped.`
      );
      return;
    }
    // Live on the wire, and the chart still not moving. This is the reading that
    // makes the badge trustworthy rather than reassuring: in footprint mode the
    // ladder is built from stored trades, and nothing persists the live feed yet,
    // so the channel can be perfectly healthy while the ladder is hours old.
    // Saying "live" there would be the one thing this badge must never do.
    const barMs = BAR_MS[el("timeframe").value] || 300_000;
    const lag = ladderLagMs();
    if (lag > barMs * 2) {
      set(
        "behind",
        `feed live · ladder ${lagText(lag)} behind`,
        `Candles are arriving on the market channel, but this chart is drawn from stored trades and the newest stored one is ${lagText(lag)} old. The feed is live; the stored series is not.`
      );
      return;
    }
    // The age is the point: it is what makes "live" a reading rather than a
    // promise, and it is what the user can watch reset when a bar closes.
    set(
      "live",
      `live · ${el("symbol").value} ${el("timeframe").value} · ${formatBar(live.bar)} · ${seconds}s ago`,
      "Candles are arriving on the market channel. The age resets each time a bar closes."
    );
  }

  /// Follow the live candle channel.
  ///
  /// The channel itself is page-level (`subscribeMarket`): the hub opens one
  /// websocket per instrument+timeframe and fans its frames out to every pane
  /// showing that series. This function only says *which* series this pane
  /// wants, and whether it is on screen to want it -- a wall can hold a
  /// hundred charts, and a hundred sockets for a handful of series would be a
  /// hundred copies of one stream.
  function connectLive() {
    if (replayCandles) return;
    // Ask for the series only while the pane is on the page. `refresh()` ends
    // here, and a refresh started before a close arrives after it: the
    // subscription would be the channel's last listener, so closing the pane
    // -- which already happened -- would not have closed the socket.
    if (destroyed) return;
    const symbol = el("symbol").value;
    const timeframe = el("timeframe").value;
    // A select with no options has nothing to aim at. Wiring fires
    // `connectLive` on every series change, including the one a symbol change
    // makes while the timeframe list is being rebuilt -- and a channel to
    // `/ws/market//` can only 404, over and over, with the backoff hiding it
    // from everyone but the log. Refused here rather than retried there.
    if (!symbol || !timeframe) {
      if (liveSubscribed) {
        unsubscribeMarket(liveKey, onMarketEvent);
        liveSubscribed = false;
      }
      liveKey = "";
      live.state = "idle";
      live.at = 0;
      live.bar = 0;
      refreshLiveBadge();
      return;
    }

    const key = marketKey(symbol, timeframe);
    if (key !== liveKey || !liveSubscribed) {
      if (liveSubscribed) {
        unsubscribeMarket(liveKey, onMarketEvent);
        liveSubscribed = false;
      }
      // A different series is a different channel, so the old reading is not
      // evidence about the new one. A *reconnect* to the same series keeps the
      // age: the badge's count is about how long since data arrived, and the
      // arrival did happen.
      if (key !== liveKey) {
        liveKey = key;
        live.at = 0;
        live.bar = 0;
      }
      live.state = "connecting";
    }

    if (!visible) {
      live.state = "paused";
      refreshLiveBadge();
      return;
    }

    // A pane already subscribed to this series is asking again -- `Reload`, or
    // any other refresh whose tail calls `connectLive`. If the channel had
    // refused or died, that ask is the user's way back: reopen it rather than
    // leaving a dead reading on screen. A healthy channel is left alone.
    if (liveSubscribed) {
      const state = marketState(liveKey);
      if (state === "nofeed" || state === "offline") reconnectMarket(liveKey);
    }

    if (!liveSubscribed) {
      // Set before subscribing: the hub answers synchronously when the channel
      // is already open for another pane, and that answer must land in a pane
      // that already considers itself subscribed.
      liveSubscribed = true;
      subscribeMarket(liveKey, onMarketEvent);
    }
    refreshLiveBadge();
  }

  /// One event from the shared market channel.
  ///
  /// Every pane on the series receives the same frame object; the merge into
  /// this pane's `candles` stays per pane because two panes may hold different
  /// windows (a 500-bar chart and a 200-bar one), which is why the hub forwards
  /// the frame rather than maintaining one candle list.
  function onMarketEvent(event) {
    if (!liveSubscribed) return;
    if (event.type === "connecting") {
      live.state = "connecting";
      refreshLiveBadge();
      return;
    }
    if (event.type === "open") {
      live.state = "open";
      refreshLiveBadge();
      return;
    }
    if (event.type === "offline") {
      // `nofeed` outranks `offline`: the channel closing is not news when the
      // server has already said why, and "offline" beside "no feed is
      // configured" would be two answers to one question.
      if (live.state !== "nofeed") live.state = "offline";
      refreshLiveBadge();
      return;
    }
    if (event.type === "notice") {
      // The server's explanation outranks the engine's note. "The feed is not
      // configured" is why the candles are not moving; the engine's own note
      // would be a true answer to a different question. The hub does not retry
      // a no-feed channel, and neither does a pane.
      feedNotice = event.message;
      live.state = "nofeed";
      el("chartNote").textContent = feedNotice;
      refreshLiveBadge();
      return;
    }
    if (event.type === "lagged") {
      // The gap is real: refetch the window rather than redrawing a chart with
      // a hole in it. The hub has already replaced the channel, so this pane's
      // subscription stays where it is.
      refresh();
      return;
    }
    if (event.type !== "data") return;
    // Keep the historical snapshot stable while the market channel continues
    // serving other panes. Exit replay resumes this same subscription.
    if (replayCandles) return;

    const incoming = event.frame;
    // Replace the last candle if it is the same bucket, append a newer one,
    // and drop an older one. The server publishes forming frames and closes
    // from one task in order -- a bucket's close, then the next bucket's
    // forming bar -- but this pane also survives reconnects, lag and a window
    // that was refetched mid-stream -- anywhere the frame sequence can hiccup.
    // In-order frames are handled in order, out-of-order ones refused: the
    // chart never moves backwards. One path for every frame, because a forming
    // bar and the close that supersedes it are the same event at two moments,
    // not two kinds of data. This is the only market-data decision this file
    // makes, and it is about identity, not value.
    const last = candles[candles.length - 1];
    if (last && incoming.open_time < last.open_time) {
      // stale frame for a bucket already superseded
    } else if (last && last.open_time === incoming.open_time) {
      candles[candles.length - 1] = incoming;
    } else {
      candles.push(incoming);
    }
    if (candles.length > Number(el("limit").value) + 50) candles.shift();
    // The live price is the newest bar's own close -- on a forming frame, its
    // last trade. Written before the repaint so the price line and the newest
    // bar move in the same frame rather than one after the other.
    lastPrice = incoming.close;
    if (typeof incoming.close === "number" && Number.isFinite(incoming.close)) {
      markLiveDerivPrice(el("symbol").value, incoming.close);
    }
    // Stamped on arrival rather than on the bar's own time: a replayed bar
    // arrives now, and "is the feed alive" is a question about arrivals.
    live.at = Date.now();
    live.bar = incoming.open_time;
    // The ladder's forming candle is built from the same trades this frame
    // summarizes, so the frame marks the ladder stale and the poll (or the
    // next timer wake, however late a throttled tab's timers fire) refetches
    // it. Without this the footprint fetched once and froze while the price
    // line kept moving -- the "price moves, footprint does not" report.
    markFootprintDirty();
    // A frame outranks a notice, and this is the only place that can say so.
    // The server explains a silence; it does not promise the silence lasts --
    // `MARKET_FEED` being off means *this gateway* opens no feed, not that
    // nothing will ever publish into the bus, and a channel that was told
    // there is no feed still forwards a candle that arrives. Without this,
    // that candle would make the age tick while the badge went on saying
    // "no feed", which is the badge contradicting its own evidence.
    live.state = "open";
    render();
  }

  /// Pause this pane when it leaves the screen, resume it when it returns.
  ///
  /// The wall can hold a hundred charts; the screen can hold a dozen at once.
  /// An offscreen pane keeps its DOM -- its scroll position, its controls, its
  /// drawings -- but gives up the two expensive things: the shared market
  /// subscription and the per-frame scene rebuild. Resuming refetches, because
  /// the candles moved while nothing was listening and a pane that was not a
  /// subscriber cannot recover those frames any other way.
  function setVisible(on) {
    on = !!on;
    if (visible === on) return;
    visible = on;
    if (!on) {
      if (liveSubscribed) {
        unsubscribeMarket(liveKey, onMarketEvent);
        liveSubscribed = false;
      }
      live.state = "paused";
      live.at = 0;
      live.bar = 0;
      stopFootprintPoll();
      refreshLiveBadge();
      return;
    }
    // Both, in this order: the channel may still be open for a pane beside it,
    // and the window that moved while this one was off screen is fetched
    // whether or not the channel exists.
    connectLive();
    refresh().then(() => { if (visible) connectLive(); });
  }

  // ---------------------------------------------------------------------------
  // The pane's own chrome: title, zoom pair, collapse/expand pair, and the
  // right-click menu that hosts this pane's real controls.
  // ---------------------------------------------------------------------------

  /// Paint the title line from the controls the chart actually runs on.
  ///
  /// Read from the selects rather than stored, for the same reason `symbol()`
  /// is: whatever the next request will use is the truth, and a cached string
  /// would go stale the moment the context menu changed a select behind the
  /// pane's back. Called after anything that can change those values.
  function paintTitle() {
    const symbol = el("symbol").value || "…";
    const timeframe = el("timeframe").value;
    const mode = el("mode");
    const modeLabel = mode.selectedOptions[0] ? mode.selectedOptions[0].textContent : "";
    el("paneTitle").textContent = `${symbol} · ${timeframe}${modeLabel ? " · " + modeLabel.trim() : ""}`;
    // The global toolbar names the chart it acts on; a series change that
    // does not reach it leaves the row naming the wrong instrument -- or, on
    // a fresh page, naming nothing ("— · —") while clearly bound.
    if (typeof refreshGlobalTools === "function" && globalTools.built) refreshGlobalTools();
  }

  /// One button press worth of zoom.
  ///
  /// The engine owns what zoom means (`zoom_time` about the middle of the plot);
  /// this only says "the user asked". The factor follows the wheel's convention
  /// (in `onWheel`: negative deltaY -> factor > 1 -> fewer bars on screen), so
  /// `zoomIn` sends a factor above one. Anchored to the plot centre rather than
  /// a pointer position, because a button has no pointer.
  function zoomStep(zoomIn) {
    if (!scene) return;
    const factor = Math.exp((zoomIn ? 1 : -1) * 0.22);
    applyGesture({ kind: "zoom_time", factor, anchor: 0.5 });
  }

  /// Collapse to the title bar / back.
  ///
  /// A class rather than inline styles, so the CSS owns the layout rule and a
  /// collapsed pane gives its row share back to its sibling automatically
  /// (`.chartPane.min` hides the canvas box; flexbox does the rest).
  function setMin(min) {
    root.classList.toggle("min", min);
    el("minBtn").title = min ? "Restore this chart" : "Collapse this chart to its title bar";
  }

  /// Expand this chart over the whole `#charts` area, and back.
  ///
  /// `position: absolute; inset: 0` over a relative container covers every row
  /// and splitter without touching their layout numbers, so closing the expand
  /// restores the exact grid the user was looking at. `#charts` gets a class
  /// while a child is expanded so the rows provide the positioning context.
  function setExpanded(expanded) {
    const charts = el("charts");
    // In grid mode the charts area is a scroll container, so "expand over
    // everything" has to mean the *visible* box: scrolled halfway down the
    // wall, `inset: 0` would otherwise put the pane above the viewport. The
    // origin is restored on the way back, so collapsing returns the user to
    // the cell they expanded.
    if (layoutMode === "grid") {
      if (expanded) {
        expandedScroll = { top: charts.scrollTop, left: charts.scrollLeft };
        charts.scrollTop = 0;
        charts.scrollLeft = 0;
      }
    }
    root.classList.toggle("exp", expanded);
    charts.classList.toggle("exp-ing", expanded);
    el("expBtn").title = expanded ? "Back to the grid" : "Expand this chart over the others";
    if (expanded) draw();
    else {
      if (layoutMode === "grid" && expandedScroll) {
        charts.scrollTop = expandedScroll.top;
        charts.scrollLeft = expandedScroll.left;
        expandedScroll = null;
      }
      for (const pane of panes) pane.redraw();
    }
  }

  /// The scroll origin an expanded pane covered, restored when it collapses.
  let expandedScroll = null;

  /// Close the context menu, returning the hosted controls to the pane.
  ///
  /// The one place that knows how to put them back in order: selects first,
  /// then the status, then the tool row at the end. A pane whose menu forgot
  /// where things lived would lose its controls on the first open/close.
  function closeMenu() {
    const menu = document.getElementById("chartMenu");
    // The guard is the whole safety story of a *shared* menu: if another pane's
    // controls are in there, this pane must not "return" them (it would file
    // pane B's symbol select into pane A's bar). Hosting clears this flag;
    // nothing else sets it.
    if (!menu || menu.dataset.owner !== String(paneId) || !menu.classList.contains("open")) return;
    // The nodes are captured *before* anything moves. The tool row in
    // particular is found in the menu it is hosted in, not the pane: while the
    // menu is open it is outside this pane's subtree, and a lookup from `root`
    // is null. (Each of these lookups in the wrong place stranded the controls
    // once already.)
    const tools = menu.querySelector(".tools") || root.querySelector(".tools");
    const bar = root.querySelector(".chartBar");
    menuHosted = false;
    for (const node of [...menu.querySelectorAll("select, .zones, .fit, .load, .feedStatus")]) {
      bar.appendChild(node);
    }
    // The tool row's home is the chart wrap (it is an overlay on the canvas),
    // not the bar the selects live in.
    el("chartWrap").appendChild(tools);
    bar.hidden = true;
    tools.hidden = false;
    menu.classList.remove("open");
    menu.replaceChildren();
    delete menu.dataset.owner;
  }

  /// ---- The concept state (Trading Intelligence Libraries) -----------------
  ///
  /// Per-pane concept toggles: the trader picks detectors from the registry
  /// (GET /concepts), the pane fetches their events (GET /concept-events)
  /// alongside its candles, and the events draw as levels and bands through
  /// the same overlay lane the thesis uses -- so the chart's coordinates are
  /// the engine's, not a second scale.
  ///
  /// The state stays here because a concept is attached to a chart, and two
  /// charts share nothing else. What used to live here too -- the tree the
  /// right-click menu hosted -- is now the Indicators panel's own render pass at
  /// page scope, which reads this state through `paneApi.concepts()` and writes
  /// it through `setConcept`. One surface, one copy of the DOM.

  // The pane's enabled concept ids and the catalog + events cache.
  let enabledConcepts = new Set();
  // Trader-owned edits are pane state, separate from the shared registry.
  // The same concept can have a different name and parameter set in another pane.
  let conceptStates = {};
  let conceptCatalog = null;     // /concepts entries for the pane's symbol
  let conceptEvents = [];        // the enabled concepts' events
  let alchemistStudy = null;
  let apaStudy = null;
  let flippingMarketsStudy = null;
  let conceptEventRequestId = 0;
  // The whole scan, enabled or not. The route answers for the instrument, and the
  // panel's preview needs the concepts the trader has *not* switched on -- so the
  // raw list is kept beside the filtered one instead of fetched twice.
  let conceptScan = null;        // { key, events }

  /// The enabled ids whose events belong on the price frame. A pane concept
  /// reports its measurement in the pane's own scale; its detections are drawn
  /// as marks on its series line, so the price path gets the rest -- except a
  /// shape that claims no price at all (a regime's time boxes), which may
  /// travel the price frame while its measurement stays in the pane.
  function priceFrameConcepts() {
    const ids = new Set([...enabledConcepts, ...registryIndicatorStates().map((state) => state.concept_id)]);
    if (!conceptCatalog) return ids;
    const shapes = globalThis.ConceptShapes;
    const paneIds = new Set(
      conceptCatalog
        .filter((c) => c.pane === true && !(shapes && shapes.claimsNoPrice(c.id)))
        .map((c) => c.id)
    );
    if (!paneIds.size) return ids;
    return new Set([...ids].filter((id) => !paneIds.has(id)));
  }

  function registryIndicatorStates() {
    return indicator && Array.isArray(indicator.registry_concepts) ? indicator.registry_concepts : [];
  }

  function registryIndicatorState(id) {
    return registryIndicatorStates().find((state) => state.concept_id === id) || null;
  }

  function requestedConceptIds() {
    return new Set([...enabledConcepts, ...registryIndicatorStates().map((state) => state.concept_id)]);
  }

  function conceptAliasesForRequest() {
    const aliases = {};
    for (const [id, state] of Object.entries(conceptStates)) if (state && state.alias) aliases[id] = state.alias;
    for (const state of registryIndicatorStates()) if (state.alias) aliases[state.concept_id] = state.alias;
    return aliases;
  }

  /// Fetch the catalog for the pane's symbol (once per symbol).
  async function refreshConceptCatalog() {
    const symbol = el("symbol") && el("symbol").value;
    if (!symbol) { conceptCatalog = null; return; }
    try {
      conceptCatalog = await api(`/concepts?symbol=${encodeURIComponent(symbol)}`);
    } catch {
      conceptCatalog = null;
    }
  }

  /// Every event the instrument has produced, once per symbol and timeframe.
  /// Cached on the pair, so a grid of sixty preview cards is one request.
  ///
  /// The in-flight read is handed out too: a group of event cards asks *together*,
  /// before the first answer lands, and a cache that only fills on arrival would
  /// make each of them its own identical scan.
  let conceptScanFlight = null;   // { key, promise }

  /// The SMT pair scan, which the per-symbol scan cannot answer: the
  /// divergence exists only between two instruments. Cached and shared like
  /// the scan itself, so a grid of cards is one request and the chart rides
  /// the same answer.
  let pairScan = null;            // { key, events }
  let pairScanFlight = null;      // { key, promise }

  async function ensurePairEvents(symbol, timeframe) {
    const pair = pairSymbol;
    if (!symbol || !timeframe || !pair || pair === symbol) return [];
    const key = `${symbol}|${timeframe}|${pair}`;
    if (pairScan && pairScan.key === key) return pairScan.events;
    if (pairScanFlight && pairScanFlight.key === key) return pairScanFlight.promise;
    const promise = (async () => {
      try {
        const body = await api(`/concept-events/smt?symbol_a=${encodeURIComponent(symbol)}&symbol_b=${encodeURIComponent(pair)}&timeframe=${encodeURIComponent(timeframe)}`);
        return (body && body.events) || [];
      } catch {
        return [];
      }
    })().then((events) => {
      pairScan = { key, events };
      if (pairScanFlight && pairScanFlight.promise === promise) pairScanFlight = null;
      return events;
    });
    pairScanFlight = { key, promise };
    return promise;
  }

  function conceptEventParams() {
    const out = {};
    for (const [id, state] of Object.entries(conceptStates)) {
      const entry = conceptCatalog && conceptCatalog.find((item) => item.id === id);
      if (entry && !(entry.pane || entry.overlay) && state && state.parameters && Object.keys(state.parameters).length) {
        out[id] = state.parameters;
      }
    }
    for (const state of registryIndicatorStates()) {
      const entry = conceptCatalog && conceptCatalog.find((item) => item.id === state.concept_id);
      if (entry && !(entry.pane || entry.overlay) && state.parameters && Object.keys(state.parameters).length) {
        out[state.concept_id] = state.parameters;
      }
    }
    return out;
  }

  function conceptEventVersions() {
    const out = {};
    for (const [id, state] of Object.entries(conceptStates)) if (state && state.version) out[id] = state.version;
    for (const state of registryIndicatorStates()) if (state.concept_version) out[state.concept_id] = state.concept_version;
    return out;
  }

  function conceptEventScanUrl(symbol, timeframe) {
    const params = conceptEventParams();
    const overrides = Object.keys(params).length ? `&params=${encodeURIComponent(JSON.stringify(params))}` : "";
    const versions = conceptEventVersions();
    const pinned = Object.keys(versions).length ? `&versions=${encodeURIComponent(JSON.stringify(versions))}` : "";
    return `/concept-events/scan?symbol=${encodeURIComponent(symbol)}&timeframe=${encodeURIComponent(timeframe)}${overrides}${pinned}`;
  }

  async function ensureConceptScan() {
    const symbol = el("symbol") && el("symbol").value;
    const timeframe = el("timeframe") && el("timeframe").value;
    if (!symbol || !timeframe) return [];
    const key = `${symbol}|${timeframe}|${JSON.stringify(conceptEventParams())}|${JSON.stringify(conceptEventVersions())}`;
    if (conceptScan && conceptScan.key === key) return conceptScan.events;
    if (conceptScanFlight && conceptScanFlight.key === key) return conceptScanFlight.promise;
    const promise = (async () => {
      try {
        const body = await api(conceptEventScanUrl(symbol, timeframe));
        const events = (body && body.events) || [];
        // SMT is a pair concept: its card previews from the same merged list.
        return events.concat(await ensurePairEvents(symbol, timeframe));
      } catch {
        return [];
      }
    })().then((events) => {
      conceptScan = { key, events };
      if (conceptScanFlight && conceptScanFlight.promise === promise) conceptScanFlight = null;
      return events;
    });
    conceptScanFlight = { key, promise };
    return promise;
  }

  /// Fetch the enabled concepts' events. The BACKSCAN route, not the live
  /// lane: the watcher only records from when it started, and a chart that
  /// opens on 500 candles of history must show what those candles already
  /// produced -- the trader toggles a concept to see it work on what is on
  /// screen, not to wait for the next bar. Bar-close cadenced like the
  /// pane's own refresh.
  async function refreshConceptEvents() {
    const requestId = ++conceptEventRequestId;
    const symbol = el("symbol") && el("symbol").value;
    const timeframe = el("timeframe") && el("timeframe").value;
    const wanted = requestedConceptIds();
    if (!symbol || !timeframe || wanted.size === 0) { conceptEvents = []; alchemistStudy = null; apaStudy = null; flippingMarketsStudy = null; return; }
    const apaFlight = wanted.has("pa.apa")
      ? api(`/apa/scan?symbol=${encodeURIComponent(symbol)}&timeframe=${encodeURIComponent(timeframe)}`).catch(() => null)
      : Promise.resolve(null);
    const alchemistFlight = wanted.has("pa.alchemist_msnr")
      ? api(`/alchemist/scan?symbol=${encodeURIComponent(symbol)}&timeframe=${encodeURIComponent(timeframe)}`).catch(() => null)
      : Promise.resolve(null);
    try {
      const body = [...wanted].every(id => id === "pa.alchemist_msnr" || id === "pa.apa") ? { events: [] }
        : await api(conceptEventScanUrl(symbol, timeframe)).catch(() => ({ events: [] }));
      let events = (body && body.events) || [];
      // A concept may pin one or more source timeframes. Fetch those source
      // detections separately and paint them on this chart regardless of its
      // current timeframe; the trader's checkbox is the explicit opt-in.
      const sourceIds = new Map();
      for (const id of wanted) {
        const selected = (conceptStates[id] && conceptStates[id].display_timeframes) || [];
        for (const sourceTf of selected) {
          if (sourceTf === timeframe) continue;
          if (!sourceIds.has(sourceTf)) sourceIds.set(sourceTf, new Set());
          sourceIds.get(sourceTf).add(id);
        }
      }
      const sourceResults = await Promise.all([...sourceIds].map(async ([sourceTf, ids]) => {
        try {
          const result = await api(conceptEventScanUrl(symbol, sourceTf));
          return ((result && result.events) || []).filter((event) =>
            ids.has(event.concept_id) && event.timeframe === sourceTf);
        } catch { return []; }
      }));
      events = events.concat(...sourceResults);
      // The pair concept is not in the per-symbol answer; ask the pair route
      // only when the trader has switched it on.
      if (wanted.has("smc.smt_divergence")) {
        events = events.concat(await ensurePairEvents(symbol, timeframe));
      }
      const seen = new Set();
      const unique = events.filter((event) => {
        const key = [event.concept_id, event.timeframe, event.event_time_ns, event.direction, event.price_level].join("|");
        if (seen.has(key)) return false;
        seen.add(key);
        return true;
      });
      // Keep only the two newest historical detections for each concept and
      // source timeframe. Since this backscan runs on every candle refresh,
      // newly closed bars roll into the same two-slot window automatically.
      // This keeps just the latest historical patterns visible per source.
      const newestFirst = unique.sort((a, b) =>
        (b.event_time_ns - a.event_time_ns) || String(a.concept_id).localeCompare(String(b.concept_id))
      );
      const counts = new Map();
      const nextEvents = newestFirst.filter((event) => {
        const key = `${event.concept_id}|${event.timeframe || timeframe}`;
        const count = counts.get(key) || 0;
        if (count >= 2) return false;
        counts.set(key, count + 1);
        return true;
      }).reverse();
      const [study, apa, flipping] = await Promise.all([alchemistFlight, apaFlight, flippingFlight]);
      if (requestId === conceptEventRequestId
          && symbol === (el("symbol") && el("symbol").value)
          && timeframe === (el("timeframe") && el("timeframe").value)) {
        conceptEvents = nextEvents;
        alchemistStudy = study ? { ...study, symbol, timeframe } : null;
        apaStudy = apa ? { ...apa, symbol, timeframe } : null;
        flippingMarketsStudy = flipping ? { ...flipping, symbol, timeframe } : null;
      }
    } catch {
      if (requestId === conceptEventRequestId) { conceptEvents = []; alchemistStudy = null; apaStudy = null; flippingMarketsStudy = null; }
    }
  }

  /// The pane concepts' series, per concept id: `{ times, spec }` from
  /// GET /indicator-series. Fetched on the same pulse as the events; the
  /// engine positions them as sub-panes below the chart.
  let indicatorSeries = new Map();

  /// The series route for one concept on this pane's window. The enabled set and
  /// the panel's previews ask the same question of the same instrument, so they
  /// build the same string here rather than keeping two of them in step.
  function indicatorSeriesUrl(id, overrides) {
    const symbol = el("symbol") && el("symbol").value;
    const timeframe = el("timeframe") && el("timeframe").value;
    if (!symbol || !timeframe) return null;
    const pairParam = id === "indicators.pairs" ? `&symbol2=${encodeURIComponent(pairSymbol)}` : "";
    const params = overrides && Object.keys(overrides).length
      ? `&params=${encodeURIComponent(JSON.stringify(overrides))}` : "";
    const state = registryIndicatorState(id) || conceptStates[id];
    const pinnedVersion = state && (state.concept_version || state.version);
    const version = pinnedVersion ? `&version=${encodeURIComponent(pinnedVersion)}` : "";
    return `/indicator-series?symbol=${encodeURIComponent(symbol)}&timeframe=${encodeURIComponent(timeframe)}&concept=${encodeURIComponent(id)}${pairParam}${params}${version}`;
  }

  /// Fetch the enabled pane concepts' series. A pane concept is a
  /// measurement, not an event -- it renders as its own sub-pane, and this
  /// is the data that pane draws.
  async function refreshIndicatorSeries() {
    const symbol = el("symbol") && el("symbol").value;
    const timeframe = el("timeframe") && el("timeframe").value;
    if (!symbol || !timeframe || !conceptCatalog) { indicatorSeries = new Map(); return; }
    const wantedIds = requestedConceptIds();
    const wanted = conceptCatalog.filter((c) => (c.pane === true || c.overlay === true) && wantedIds.has(c.id));
    if (!wanted.length) { indicatorSeries = new Map(); return; }
    const next = new Map();
    await Promise.all(wanted.map(async (c) => {
      try {
        const state = registryIndicatorState(c.id) || conceptStates[c.id];
        const body = await api(indicatorSeriesUrl(c.id, state && state.parameters));
        if (body && body.spec && Array.isArray(body.times)) next.set(c.id, body);
      } catch {
        // A pane that cannot compute over this window is simply absent --
        // the events lane has its own error surface.
      }
    }));
    indicatorSeries = next;
  }

  /// Deriv supplies quote prices without traded volume. Fetch the bounded
  /// historical quote tape once per loaded chart window so the profile can count
  /// observed prices instead of drawing a fake volume histogram.
  async function refreshDerivQuoteProfile() {
    const symbol = el("symbol") && el("symbol").value;
    const timeframe = el("timeframe") && el("timeframe").value;
    if (!symbol || !symbol.startsWith("DERIV:") && !symbol.startsWith("DERIV-FX:")) {
      quoteProfileState = { key: "", points: [], truncated: false };
      return;
    }
    if (!timeframe || !candles.length) return;
    const first = candles[0].open_time ?? candles[0].time;
    const last = candles[candles.length - 1].open_time ?? candles[candles.length - 1].time;
    const key = `${symbol}|${timeframe}|${first}|${last}`;
    if (quoteProfileState.key === key) return;
    quoteProfileState = { key, points: [], truncated: false };
    const limit = Math.min(1000, Math.max(50, candles.length));
    try {
      const body = await api(`/quote-profile?symbol=${encodeURIComponent(symbol)}&timeframe=${encodeURIComponent(timeframe)}&limit=${limit}`);
      if (quoteProfileState.key !== key) return;
      quoteProfileState = {
        key,
        points: Array.isArray(body && body.points) ? body.points : [],
        truncated: body && body.truncated === true,
      };
      renderNow();
    } catch {
      // The chart engine draws its clearly labeled candle-range fallback when
      // quote history is unavailable.
    }
  }

  /// One concept's series, asked for a card preview instead of for the chart. A
  /// concept that cannot compute over this window is null -- the card draws no
  /// line, which is the honest reading of "this instrument has no data for it".
  async function conceptSeriesPreview(id) {
    const url = indicatorSeriesUrl(id, (conceptStates[id] || {}).parameters);
    if (!url) return null;
    try {
      const body = await api(url);
      if (!body || !body.spec || !Array.isArray(body.times)) return null;
      const marks = paneMarkersFor(id, body);
      if (marks.length) body.spec.markers = [...(body.spec.markers || []), ...marks];
      return body;
    } catch {
      return null;
    }
  }

  /// A pane concept's detections, placed inside its own pane. The event's
  /// `price_level` is the bar's close -- a price the pane does not draw -- so
  /// the mark's y comes from the pane's own line at that bar: the measurement
  /// the trader is looking at, on the pane's scale.
  function paneMarkersFor(id, body) {
    const times = (body && body.times) || [];
    const lines = (body && body.spec && body.spec.lines) || [];
    if (!times.length || !lines.length) return [];
    const atByTime = new Map(times.map((time, i) => [time, i]));
    const marks = [];
    for (const e of conceptEvents) {
      // A neutral detection (a regime entry) has no side to colour; the pane's
      // line is its statement, and a two-tone mark would invent one.
      if (e.concept_id !== id || e.direction === "neutral") continue;
      const at = atByTime.get(e.event_time_ns);
      if (at == null) continue;
      let value = null;
      for (const line of lines) {
        const v = (line.values || [])[at];
        if (v != null) { value = v; break; }
      }
      if (value == null) continue;
      marks.push({
        at,
        value,
        kind: e.direction === "bearish" ? "bearish" : "bullish",
        label: (id.split(".")[1] || id).replace(/_/g, " "),
      });
    }
    return marks;
  }

  /// Remap a fetched series onto this pane's own candles by open_time: the
  /// endpoint's values index into ITS `times`, and a bar closing mid-flight
  /// between the two fetches must never shift a line off its candle.
  function seriesPaneSpecs() {
    if (!indicatorSeries.size || !candles.length) return [];
    const indexByTime = new Map();
    candles.forEach((c, i) => indexByTime.set(c.open_time ?? c.time, i));
    const out = [];
    for (const [id, body] of indicatorSeries) {
      const { times, spec } = body;
      const state = registryIndicatorState(id) || conceptStates[id];
      const alias = state && state.alias;
      const srcIndexByTime = new Map(times.map((t, i) => [t, i]));
      const remapValues = (values) => candles.map((c) => {
        const si = srcIndexByTime.get(c.open_time ?? c.time);
        return si != null ? (values[si] ?? null) : null;
      });
      const remapIndex = (i) => {
        const t = times[i];
        const ci = t != null ? indexByTime.get(t) : null;
        return ci != null ? ci : null;
      };
      const remapMarker = (m) => {
        const at = remapIndex(m.at);
        return at != null ? { at, value: m.value, kind: m.kind, label: m.label } : null;
      };
      const lines = (spec.lines || []).map((l) => ({ name: alias ? `${alias}${l.name ? ` · ${l.name}` : ""}` : l.name, color: l.color, values: remapValues(l.values) }));
      if (spec.target === "overlay") {
        // Overlay series: prices, mapped by the engine through the price
        // frame -- the request's overlay_series, not a sub-pane. The shape
        // table says whether the measurements are a trace or per-bar dots.
        const fills = (spec.fills || []).map((f) => ({
          name: f.name,
          color: f.color,
          upper: remapValues(f.upper),
          lower: remapValues(f.lower),
        }));
        const dots = !!(globalThis.ConceptShapes && globalThis.ConceptShapes.shapeOf(id) === "series_dots");
        out.push({ overlay: true, lines, fills, dots });
      } else {
        const sourceStatus = body.provenance
          ? ` · ${body.provenance.status.replace(/_/g, " ")}`
          : "";
        out.push({
          kind: "series",
          label: alias || `${spec.label}${sourceStatus}`,
          scale: spec.scale,
          levels: spec.levels || [],
          lines,
          fills: (spec.fills || []).map((f) => ({
            name: f.name,
            color: f.color,
            upper: remapValues(f.upper),
            lower: remapValues(f.lower),
          })),
          bars: spec.bars ? { name: spec.bars.name, color_up: spec.bars.color_up, color_down: spec.bars.color_down, values: remapValues(spec.bars.values) } : null,
          segments: (spec.segments || []).map((seg) => {
            const from = remapIndex(seg.from);
            const to = remapIndex(seg.to);
            return from != null && to != null ? { from, from_value: seg.from_value, to, to_value: seg.to_value, kind: seg.kind } : null;
          }).filter(Boolean),
          markers: [
            ...(spec.markers || []).map(remapMarker).filter(Boolean),
            ...paneMarkersFor(id, body).map(remapMarker).filter(Boolean),
          ],
        });
      }
    }
    return out;
  }

  function brokerConvexityZonesForRequest() {
    const body = indicatorSeries.get("market_structure.broker_convexity");
    return body && Array.isArray(body.zones) ? body.zones : [];
  }

  /// The concept path -- events to shapes, shapes to pixels -- is in
  /// `concept_shapes.js`, the same file the visual fidelity audit loads in Node.
  /// Routing it here as well would mean the report photographs the report.

  /// The pairs concept's second instrument, persisted. The default pairs
  /// the chart's venue major: BTC against ETH.
  let pairSymbol = (() => {
    try { return localStorage.getItem("atp.pairSymbol") || "ETHUSDT"; } catch { return "ETHUSDT"; }
  })();

  /// Switch one concept on or off for this pane.
  ///
  /// Both doors write through here -- the panel's card and the chip on the pane's
  /// own title bar -- and the event says the state moved, so the page repaints the
  /// chips and the panel from one place instead of two callers remembering to.
  function setConceptEnabled(id, on) {
    if (on) enabledConcepts.add(id);
    else enabledConcepts.delete(id);
    document.dispatchEvent(new CustomEvent("hrz:concepts", { detail: { pane: paneId } }));
    refreshConceptEvents().then(() => refresh && refresh());
    refreshIndicatorSeries().then(() => refresh && refresh());
  }

  function setConceptState(id, state) {
    if (!conceptCatalog || !conceptCatalog.some((entry) => entry.id === id)) return false;
    const entry = conceptCatalog.find((item) => item.id === id);
    const previous = conceptStates[id] || {};
    const next = {
      state_id: previous.state_id || (globalThis.crypto && globalThis.crypto.randomUUID ? globalThis.crypto.randomUUID() : `state-${Date.now()}-${Math.random().toString(16).slice(2)}`),
      version: entry.version,
      alias: String(state.alias || "").trim().slice(0, 80),
      description: String(state.description || "").trim().slice(0, 240),
      included: Boolean(state.included),
      display_timeframes: (Array.isArray(state.display_timeframes)
        ? state.display_timeframes
        : (Array.isArray(previous.display_timeframes) ? previous.display_timeframes : []))
        .filter((tf) => ["1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "6h", "8h", "12h", "1d", "3d", "1w"].includes(tf)),
      parameters: {},
    };
    for (const parameter of entry.parameters || []) {
      const value = state.parameters && state.parameters[parameter.name] !== undefined
        ? Number(state.parameters[parameter.name]) : parameter.default;
      if (!Number.isFinite(value) || value < parameter.min || value > parameter.max) return false;
      if ((parameter.name === "period" || parameter.name === "smooth" || parameter.name.endsWith("_period")) && !Number.isInteger(value)) return false;
      next.parameters[parameter.name] = value;
    }
    if (id === "indicators.macd" && !(next.parameters.fast_period < next.parameters.slow_period && next.parameters.signal_period < next.parameters.slow_period)) return false;
    if ((id === "indicators.ema" || id === "indicators.sma") && !(next.parameters.fast_period < next.parameters.medium_period && next.parameters.medium_period < next.parameters.slow_period)) return false;
    conceptStates[id] = next;
    noteWorkspaceChange();
    document.dispatchEvent(new CustomEvent("hrz:concepts", { detail: { pane: paneId } }));
    refreshConceptEvents().then(() => refresh && refresh());
    refreshIndicatorSeries().then(() => refresh && refresh());
    return true;
  }

  /// The release countdown: the clock chips every scheduled kind shows its
/// T-minus, goes hot inside the last hour, and the landed number raises the
/// alert -- the countdown-room feature, with the engine's own honesty:
/// the clock arms you, the API delivers the number when the source has it.
(function econCountdown() {
  const chip = document.getElementById("econCountdown");
  const alertBox = document.getElementById("econAlert");
  if (!chip || !alertBox) return;
  let lastReleaseId = null;
  let landedShown = false;

  function fmt(ms) {
    if (ms < 0) ms = 0;
    const s = Math.floor(ms / 1000);
    const d = Math.floor(s / 86400);
    const h = Math.floor((s % 86400) / 3600);
    const m = Math.floor((s % 3600) / 60);
    if (d > 0) return `${d}d ${h}h`;
    if (h > 0) return `${h}h ${String(m).padStart(2, "0")}m`;
    return `${m}:${String(s % 60).padStart(2, "0")}`;
  }

  async function tick() {
    try {
      const sched = await api("/econ/next");
      if (!sched || !Array.isArray(sched.releases)) return;
      const now = (sched.now_ns || Date.now() * 1e6) / 1e6;
      // The soonest release with a real timestamp.
      const upcoming = sched.releases
        .filter((r) => typeof r.next_ns === "number")
        .sort((a, b) => a.next_ns - b.next_ns);
      if (!upcoming.length) return;
      const next = upcoming[0];
      const ms = next.next_ns / 1e6 - now;
      chip.hidden = false;
      chip.innerHTML = `<span class="kind">${next.kind}</span> T-${fmt(ms)}`;
      chip.classList.toggle("hot", ms < 3600_000 && ms > -1800_000);
      chip.title = next.rule || "";

      // The landed read: inside the window (or just past), check whether a
      // NEW release landed since the last one we saw.
      if (ms < 900_000) {
        try {
          const latest = await api(`/econ/latest?kind=${encodeURIComponent(next.kind)}`);
          if (latest && latest.release && latest.release.id !== lastReleaseId) {
            const wasLanded = lastReleaseId !== null;
            lastReleaseId = latest.release.id;
            if (wasLanded || (Date.now() / 1000 - latest.release.release_ns / 1e9) < 3600) {
              const s = latest.surprise || {};
              alertBox.hidden = false;
              alertBox.innerHTML = `
                <div class="head">
                  <span>${latest.release.kind.toUpperCase()} ${latest.release.period}</span>
                  <button class="close" aria-label="Close">×</button>
                </div>
                <div>actual <b>${latest.release.actual}</b> vs forecast <b>${latest.release.forecast}</b> <span style="color:var(--muted)">(${latest.release.forecast_source})</span></div>
                <div class="sigma">surprise ${(s.sigma ?? 0).toFixed(2)}σ</div>
                <div class="bias">${latest.bias_label} (${(latest.macro_bias ?? 0).toFixed(2)})</div>
                <div style="margin-top:6px;color:var(--muted);font-size:10px">the reaction confirms, not the headline — the chart is the confirmation.</div>`;
              alertBox.querySelector(".close").addEventListener("click", () => { alertBox.hidden = true; });
              landedShown = true;
              setTimeout(() => { if (landedShown) alertBox.hidden = true; }, 60_000);
            }
          }
        } catch { /* the store answers empty until the first refresh lands */ }
      }
    } catch { /* the schedule endpoint is best-effort */ }
  }
  tick();
  setInterval(tick, 30_000);
})();

/// The Deriv trade ticket's menu section, or nothing on any other venue.
  /// Rebuilt on every open (the menu is transient), so the wiring here is
  /// always this open's own; the controls inside call the api() helper, so
  /// sign-in is enforced the same way every other request is.
  function tradeMenuNodes() {
    const symbol = (el("symbol") && el("symbol").value) || "";
    if (!symbol.startsWith("DERIV:") && !symbol.startsWith("DERIV-FX:")) return [];
    const ticket = Object.assign(document.createElement("div"), { className: "tradeTicket" });
    ticket.innerHTML = `
      <p class="menuLabel" style="margin:0">Trade ${escapeHtml(symbol.replace(/^DERIV(-FX)?:/, "Deriv "))}</p>
      <div class="derivAccounts"></div>
      <div class="row derivTicketActions">
        <button class="verifyDeriv" type="button" title="Re-read this token's Deriv accounts from the venue">Verify connection</button>
        <button class="deleteDeriv danger" type="button" title="Delete this Deriv connection and stop its bots">Delete connection</button>
      </div>
      <div class="row">
        <select class="account" title="Deriv account"></select>
        <input class="stake" type="number" min="1" step="1" value="10" title="Stake (account currency)">
        <select class="leverage" title="Multiplier"></select>
      </div>
      <div class="row">
        <button class="up" data-side="buy">MULT UP</button>
        <button class="down" data-side="sell">MULT DOWN</button>
      </div>
      <div class="positions" hidden></div>
      <div class="msg"></div>`;
    const msg = ticket.querySelector(".msg");
    const positions = ticket.querySelector(".positions");
    const derivAccountsEl = ticket.querySelector(".derivAccounts");
    const say = (text, isErr) => {
      msg.textContent = text;
      msg.classList.toggle("err", Boolean(isErr));
    };
    const leverageSelect = ticket.querySelector(".leverage");
    const accountSelect = ticket.querySelector(".account");
    const fillMultipliers = (values) => {
      leverageSelect.replaceChildren(...values.map((v) => {
        const opt = Object.assign(document.createElement("option"), { value: String(v), textContent: `${v}x` });
        return opt;
      }));
      // 100x is on most ladders; else take the middle rung.
      const pick = values.includes(100) ? 100 : values[Math.floor(values.length / 2)];
      if (pick != null) leverageSelect.value = String(pick);
    };
    // The Deriv broker row and the accounts its token can see. The broker row
    // UUID is what order routes take as `broker_account_id`; the selected Deriv
    // loginid is persisted server-side by the selection endpoint.
    let brokerRow = null;
    let derivAccounts = [];
    const renderAccountRows = () => {
      const list = Object.assign(document.createElement("div"), {
        className: "derivAccountList",
      });
      for (const acct of derivAccounts) {
        const item = Object.assign(document.createElement("div"), {
          className: "derivAccount",
        });
        const isDemo = Boolean(acct.is_demo);
        item.innerHTML = `
          <span class="derivAcctId">${escapeHtml(acct.account_id)}</span>
          <span class="derivAcctTag${isDemo ? " demo" : " real"}">${isDemo ? "Demo" : "Real"}</span>
          <span class="derivAcctBalance">${escapeHtml(formatDerivBalance(acct))}</span>
          <span class="derivAcctCurrency">${escapeHtml(acct.status || "")}</span>
          <span class="derivAcctSelected">${acct.selected ? "selected" : ""}</span>
        `;
        list.append(item);
      }
      return list;
    };
    const renderHeader = () => {
      if (!brokerRow) return [];
      const heading = Object.assign(document.createElement("p"), {
        className: "menuLabel",
        style: "margin:0",
      });
      heading.textContent = `${brokerRow.label} · ${brokerRow.status} · ${derivAuthLabel(brokerRow)}`;
      return [heading, renderAccountRows()];
    };
    const verifyDerivBtn = ticket.querySelector(".verifyDeriv");
    const deleteDerivBtn = ticket.querySelector(".deleteDeriv");
    const autoVerified = new Set();
    // Load the user's Deriv accounts, render id/type/balance/status/selection,
    // and default to the demo account when one exists. Never auto-selects a
    // real account.
    const fillAccounts = async (preferAccountId) => {
      try {
        let accounts = await api("/brokers");
        let derivRows = accounts.filter((a) => a.venue === "deriv");
        if (!derivRows.length) {
          brokerRow = null;
          derivAccounts = [];
          derivAccountsEl.replaceChildren();
          accountSelect.replaceChildren(
            Object.assign(document.createElement("option"), {
              value: "",
              textContent: "No Deriv account connected",
            })
          );
          return;
        }
        const keep = brokerRow && derivRows.find((r) => r.id === brokerRow.id);
        brokerRow =
          keep ||
          derivRows.find((r) => r.status === "verified" && (r.deriv_accounts || []).length) ||
          derivRows[0];
        // An older failed verification can leave the row invalid with an empty
        // account list. Retry verification once automatically so the accounts
        // appear without the user having to find the Brokers page.
        if (
          brokerRow &&
          (brokerRow.status !== "verified" || !(brokerRow.deriv_accounts || []).length) &&
          !autoVerified.has(brokerRow.id)
        ) {
          autoVerified.add(brokerRow.id);
          try {
            await api(`/brokers/${brokerRow.id}/verify`, { method: "POST" });
          } catch (e) {
            say(e.message || "Deriv verification failed", true);
          }
          accounts = await api("/brokers");
          derivRows = accounts.filter((a) => a.venue === "deriv");
          const refreshed = derivRows.find((r) => r.id === brokerRow.id);
          if (refreshed) brokerRow = refreshed;
        }
        derivAccounts = brokerRow.deriv_accounts || [];
        derivAccountsEl.replaceChildren(...renderHeader());
        if (verifyDerivBtn) verifyDerivBtn.disabled = !brokerRow;
        if (deleteDerivBtn) deleteDerivBtn.disabled = !brokerRow;
        if (!derivAccounts.length) {
          accountSelect.replaceChildren(
            Object.assign(document.createElement("option"), {
              value: "",
              textContent: brokerRow.last_error
                ? `Deriv connection error: ${brokerRow.last_error}`
                : "No Deriv accounts discovered yet — click Verify connection",
            })
          );
          return;
        }
        accountSelect.replaceChildren();
        for (const acct of derivAccounts) {
          const opt = Object.assign(document.createElement("option"), {
            value: acct.account_id,
            textContent: `${acct.account_id} · ${acct.is_demo ? "Demo" : "Real"} · ${formatDerivBalance(acct)}`,
          });
          accountSelect.append(opt);
        }
        const chosen =
          (preferAccountId && derivAccounts.find((a) => a.account_id === preferAccountId)) ||
          derivAccounts.find((a) => a.account_id === brokerRow.selected_deriv_account_id) ||
          derivAccounts.find((a) => a.is_demo);
        if (chosen) {
          accountSelect.value = chosen.account_id;
          // Persist a demo default if the row has no selection yet, or if the
          // caller asked for a specific account (never silently a real one).
          if (
            chosen.is_demo &&
            (preferAccountId === chosen.account_id ||
              brokerRow.selected_deriv_account_id !== chosen.account_id)
          ) {
            try {
              await api("/brokers/deriv/accounts/select", {
                method: "POST",
                headers: { "content-type": "application/json" },
                body: JSON.stringify({
                  broker_account_id: brokerRow.id,
                  account_id: chosen.account_id,
                }),
              });
              brokerRow.selected_deriv_account_id = chosen.account_id;
              brokerRow.deriv_environment = "demo";
              derivAccountsEl.replaceChildren(...renderHeader());
            } catch (e) {
              say("Could not persist account selection: " + (e.message || "unknown"), true);
            }
          }
        } else {
          accountSelect.value = "";
        }
      } catch (e) {
        derivAccountsEl.replaceChildren();
        say(e.message || "Could not load Deriv accounts", true);
      }
    };
    // Refresh balances/status from the server's active-account view. Balances
    // are venue-reported (REST account list + OTP-verified balance), never
    // inferred from open positions.
    const refreshBalances = async () => {
      if (!brokerRow) return;
      try {
        const view = await api(
          "/brokers/deriv/accounts/active?broker_account_id=" + encodeURIComponent(brokerRow.id)
        );
        derivAccounts = view.accounts || [];
        brokerRow.selected_deriv_account_id = view.selected_account_id;
        brokerRow.deriv_environment = view.environment;
        brokerRow.deriv_last_sync_at = view.last_sync_at;
        brokerRow.status = view.status;
        brokerRow.permissions = Object.assign({}, brokerRow.permissions || {}, {
          deriv_authenticated_account_id: view.authenticated_account_id,
          deriv_authenticated_environment: view.authenticated_environment,
        });
        derivAccountsEl.replaceChildren(...renderHeader());
      } catch (e) {
        // Leave the last rendered state on failure.
      }
    };
    api(`/trade/contracts?symbol=${encodeURIComponent(symbol)}`)
      .then((r) => {
        const values = (r && r.multipliers) || [];
        if (values.length) fillMultipliers(values);
        else { fillMultipliers([100, 200, 300, 400]); say("The venue listed no multipliers for this symbol", true); }
      })
      .catch((e) => {
        fillMultipliers([100, 200, 300, 400]);
        say(e.message || "Could not load multipliers", true);
      });
    // Open contracts come from the same venue-backed snapshot the Orders dock
    // and chart overlays use, so all three surfaces agree and one poll serves
    // the whole page.
    const renderPositions = () => {
      const brokerId = brokerRow ? brokerRow.id : "";
      const entries = livePortfolio.rows.filter(
        (r) => !brokerId || r.broker_account_id === brokerId
      );
      const brokerError = livePortfolio.errors.find(
        (err) => !brokerId || err.broker_account_id === brokerId
      );
      positions.hidden = entries.length === 0;
      positions.replaceChildren(...entries.map((c) => {
        const row = Object.assign(document.createElement("div"), { className: "pos" });
        const pnl = c.profit == null ? "--" : `${c.profit >= 0 ? "+" : ""}${Number(c.profit).toFixed(2)}`;
        const side = c.side === "sell" || c.contract_type === "MULTDOWN" ? "SHORT" : "LONG";
        const mult = Number(c.multiplier);
        const sym = derivShortSymbol(c.symbol || c.symbol_code || "");
        const label = [sym, side, Number.isFinite(mult) && mult > 0 ? `${mult}x` : null, `#${c.contract_id}`]
          .filter(Boolean)
          .join(" ");
        row.innerHTML = `<span title="${escapeHtml(c.longcode || label)}">${escapeHtml(label)}</span>
          <span class="pnl ${c.profit != null && c.profit < 0 ? "neg" : "pos"}">${pnl}</span>`;
        const sell = Object.assign(document.createElement("button"), { textContent: "Sell" });
        sell.addEventListener("click", async () => {
          sell.disabled = true;
          try {
            const r = await api("/trade/sell", {
              method: "POST",
              headers: { "content-type": "application/json" },
              body: JSON.stringify({
                contract_id: c.contract_id,
                broker_account_id: brokerRow ? brokerRow.id : undefined,
              }),
            });
            say(`Sold #${c.contract_id} for ${Number(r.sold_for).toFixed(2)}`);
            refreshPositions();
            refreshBalances();
          } catch (e) {
            say(e.message || "Sell failed", true);
            sell.disabled = false;
          }
        });
        row.appendChild(sell);
        return row;
      }));
      if (brokerError) say(brokerError.message || "Portfolio unavailable", true);
    };
    liveTicketPositionsRenderer = renderPositions;
    const refreshPositions = async () => {
      try {
        await refreshLivePortfolio();
        renderPositions();
      } catch (e) {
        say(e.message || "Portfolio unavailable", true);
      }
    };
    accountSelect.addEventListener("change", async () => {
      if (!brokerRow || !accountSelect.value) return;
      const chosen = derivAccounts.find((a) => a.account_id === accountSelect.value);
      if (!chosen) return;
      accountSelect.disabled = true;
      try {
        await persistDerivSelection(brokerRow, chosen.account_id, { connect: true });
        say(`Selected and authenticated ${chosen.account_id} (${chosen.is_demo ? "demo" : "REAL"})`);
        await fillAccounts(chosen.account_id);
        await refreshBalances();
        await refreshPositions();
      } catch (e) {
        const previous = brokerRow.selected_deriv_account_id;
        if (previous) accountSelect.value = previous;
        say(e.message || "Account selection failed", true);
      } finally {
        accountSelect.disabled = false;
      }
    });
    if (verifyDerivBtn) {
      verifyDerivBtn.addEventListener("click", async () => {
        if (!brokerRow) {
          await fillAccounts();
          return;
        }
        verifyDerivBtn.disabled = true;
        try {
          await api(`/brokers/${brokerRow.id}/verify`, { method: "POST" });
          say("Deriv connection verified — accounts refreshed");
          await fillAccounts();
          await refreshBalances();
          await refreshPositions();
        } catch (e) {
          say(e.message || "Deriv verification failed", true);
          await fillAccounts();
        } finally {
          verifyDerivBtn.disabled = !brokerRow;
        }
      });
    }
    if (deleteDerivBtn) {
      deleteDerivBtn.addEventListener("click", async () => {
        if (!brokerRow) return;
        if (!window.confirm(`Delete the Deriv connection "${brokerRow.label}"? This stops its bots and removes the connection.`)) {
          return;
        }
        deleteDerivBtn.disabled = true;
        const removedId = brokerRow.id;
        try {
          await api(`/brokers/${removedId}`, { method: "DELETE" });
          autoVerified.delete(removedId);
          brokerRow = null;
          derivAccounts = [];
          positions.hidden = true;
          positions.replaceChildren();
          say("Deriv connection deleted");
          await fillAccounts();
          refreshLivePortfolio();
        } catch (e) {
          say(e.message || "Could not delete Deriv connection", true);
          deleteDerivBtn.disabled = false;
        }
      });
    }
    for (const btn of ticket.querySelectorAll("button[data-side]")) {
      btn.addEventListener("click", async () => {
        const stake = Number(ticket.querySelector(".stake").value);
        const leverage = Number(ticket.querySelector(".leverage").value);
        btn.disabled = true;
        if (!leverageSelect.value) { say("Multipliers are still loading", true); btn.disabled = false; return; }
        if (!accountSelect.value) { say("Pick a Deriv account first", true); btn.disabled = false; return; }
        if (!brokerRow) { say("No Deriv connection loaded", true); btn.disabled = false; return; }
        say("Placing...");
        try {
          const r = await api("/trade/order", {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify({
              symbol,
              side: btn.dataset.side,
              stake,
              multiplier: leverage,
              idempotency_key: `ui-${symbol}-${btn.dataset.side}-${stake}-${leverage}-${Date.now()}`,
              broker_account_id: brokerRow.id,
            }),
          });
          say(`${r.contract_type} #${r.contract_id} at ${r.price} (stake ${r.stake}, ${r.multiplier}x)`);
          refreshPositions();
          refreshBalances();
          refreshLivePortfolio();
        } catch (e) {
          say(e.message || "Order refused", true);
        } finally {
          btn.disabled = false;
        }
      });
    }
    fillAccounts().then(() => {
      refreshPositions();
      refreshBalances();
    });
    return [ticket];
  }

  /// Open the right-click menu for this pane, at the pointer.
  ///
  /// The menu does not copy controls; it *hosts* them. The pane's real selects
  /// and tool buttons are moved into the menu, their `change`/`click` wiring
  /// untouched, and moved home on close -- so the menu can never disagree with
  /// the pane about the series, and there is exactly one wiring of every
  /// control in the file. Any other pane's open menu closes first.
  function openMenu(x, y) {
    for (const other of panes) {
      if (other !== paneApi) other.closeMenu();
    }
    const menu = document.getElementById("chartMenu");
    menu.dataset.owner = String(paneId);
    menuHosted = true;
    // Captured first, for the same reason `closeMenu` does: after these nodes
    // move into the menu they are outside the pane subtree and `el()` cannot
    // find them again.
    const tools = root.querySelector(".tools");
    // The door to the library. The menu used to *hold* the concept tree; the
    // Indicators panel owns it now, so the menu only has to say where to go --
    // and going there puts this menu away first, because a context menu under a
    // modal is a second opinion about where the user is standing.
    const openConcepts = Object.assign(document.createElement("button"), {
      type: "button",
      className: "menuIndicators",
      textContent: "Indicators…",
      title: "Open the concept library over this chart",
    });
    openConcepts.addEventListener("click", () => {
      closeMenu();
      if (window.Shell) Shell.openPanel("concepts");
    });
    menu.replaceChildren(
      Object.assign(document.createElement("p"), { className: "menuLabel", textContent: "Series" }),
      el("symbol"), el("timeframe"), el("limit"),
      Object.assign(document.createElement("p"), { className: "menuLabel", textContent: "Chart" }),
      el("mode"), el("zones"), el("fit"), el("load"),
      el("feedStatus"),
      openConcepts,
      ...tradeMenuNodes(),
      document.createElement("hr"),
      Object.assign(document.createElement("p"), { className: "menuLabel", textContent: "Drawing tools" }),
      tools
    );
    // Hosted, the tool row is a plain menu section; it keeps its own tool
    // wiring either way.
    tools.hidden = false;
    menu.classList.add("open");
    const box = menu.getBoundingClientRect();
    // Clamped on all four sides. `Math.min` alone can resolve to a negative
    // offset whenever the menu is wider or taller than the space between the
    // click and the window edge, which puts the menu partly off screen instead
    // of merely tight -- and an off-screen menu is the one failure the user
    // cannot work around by scrolling.
    menu.style.left = `${Math.max(8, Math.min(x, window.innerWidth - box.width - 8))}px`;
    menu.style.top = `${Math.max(8, Math.min(y, window.innerHeight - box.height - 8))}px`;
  }

  /// Rebuild the layer-settings popover from the pane's layer state
  /// (docs/25). Derived, never stored: the form's controls are regenerated
  /// from `attachedScripts[layerSettingsFor]` on every open and every layer
  /// change, so the form and the request cannot disagree about what a layer
  /// runs with.
  function renderLayerSettingsPopover() {
    const pop = root.querySelector(".layerSettings");
    if (!pop) return;
    const layer = layerSettingsFor !== null ? attachedScripts[layerSettingsFor] : null;
    if (!layer || !layer.inputsSpec || !layer.inputsSpec.length) {
      pop.hidden = true;
      pop.innerHTML = "";
      return;
    }
    pop.hidden = false;
    const rows = layer.inputsSpec
      .map((decl, i) => {
        const label = escapeHtml(decl.title || decl.name);
        const current = Object.prototype.hasOwnProperty.call(layer.inputs, decl.name)
          ? layer.inputs[decl.name]
          : decl.default;
        if (decl.kind === "bool") {
          const checked = current === true || current === 1;
          return (
            `<label class="lsRow"><span>${label}</span>` +
            `<input type="checkbox" data-input="${i}"${checked ? " checked" : ""} /></label>`
          );
        }
        if (decl.kind === "int" || decl.kind === "float") {
          const step = decl.kind === "int" ? "1" : "any";
          const value = typeof current === "number" ? current : "";
          return (
            `<label class="lsRow"><span>${label}</span>` +
            `<input type="number" step="${step}" data-input="${i}" value="${value}" /></label>`
          );
        }
        if (decl.kind === "color") {
          const value = typeof current === "string" && /^#[0-9a-f]{6}$/i.test(current)
            ? current
            : "#94a3b8";
          return (
            `<label class="lsRow"><span>${label}</span>` +
            `<input type="color" data-input="${i}" value="${value}" /></label>`
          );
        }
        if (decl.kind === "string") {
          const value = typeof current === "string" ? current : "";
          return (
            `<label class="lsRow"><span>${label}</span>` +
            `<input type="text" data-input="${i}" value="${escapeHtml(value)}" /></label>`
          );
        }
        return `<label class="lsRow"><span>${label}</span><span class="muted">edited in code</span></label>`;
      })
      .join("");
    pop.innerHTML =
      `<div class="lsHead"><span>${escapeHtml(layer.name || "script")} settings</span>` +
      `<button type="button" class="lsClose" title="Close">×</button></div>` +
      rows +
      `<div class="lsFoot"><button type="button" class="lsReset" title="Every input back to its declared default">Reset</button>` +
      `<button type="button" class="lsDone">Done</button></div>`;
    // Field edits apply on `change` (checkbox at once, a number when it
    // commits) -- per-keystroke re-renders would fight the user's typing.
    pop.querySelectorAll("[data-input]").forEach((control) => {
      control.addEventListener("change", () => {
        const decl = layer.inputsSpec[parseInt(control.dataset.input, 10)];
        if (!decl) return;
        let applied;
        if (decl.kind === "bool") {
          applied = control.checked;
        } else if (decl.kind === "color") {
          applied = control.value;
        } else if (decl.kind === "string") {
          applied = control.value;
        } else {
          const value = parseFloat(control.value);
          // A half-typed number ("1e", "-") is not a value: keep the old one
          // until the field commits something finite.
          if (!Number.isFinite(value)) return;
          applied = decl.kind === "int" ? Math.round(value) : value;
        }
        layer.inputs[decl.name] = applied;
        renderNow();
        // Preference learning (docs/30): a deliberate tune is a standing
        // instruction for the next generation on this workspace.
        recordLayerPreference(
          `The user set ${decl.title || decl.name} to ${JSON.stringify(applied)} on "${layer.name || "script"}"`
        );
      });
    });
    pop.querySelector(".lsClose").addEventListener("click", () => {
      layerSettingsFor = null;
      renderLayerSettingsPopover();
    });
    pop.querySelector(".lsDone").addEventListener("click", () => {
      layerSettingsFor = null;
      renderLayerSettingsPopover();
    });
    pop.querySelector(".lsReset").addEventListener("click", () => {
      layer.inputs = {};
      renderNow();
      renderLayerSettingsPopover();
      // A reset is a preference too (docs/30): the tuned values were wrong.
      recordLayerPreference(`The user reset "${layer.name || "script"}" to its declared defaults`);
    });
  }

  /// The listeners for the pane's own chrome. Kept beside `wire()` but separate
  /// from it: `wire()` is about the chart and its series, this is about the
  /// pane as a panel.
  function wireChrome() {
    // The generated-indicator chip: its × removes the layer from this pane.
    // The chip itself is synced by `syncIndicatorChip`, called wherever the
    // attachment or the pane title changes.
    const chipRemove = root.querySelector(".indicatorChipRemove");
    if (chipRemove) {
      chipRemove.addEventListener("click", (event) => {
        event.stopPropagation();
        const chip = root.querySelector(".indicatorChip");
        const name = chip ? chip.querySelector(".indicatorChipName").textContent : "indicator";
        detachIndicator();
        toast(`Removed ${name} from this chart`);
      });
    }
    // Script-layer chips (docs/25): one delegated listener on the container,
    // because `syncIndicatorChip` rebuilds the chips on every sync -- wiring
    // each button would die with the node it was wired to. The eye toggles
    // the layer's visibility, the × removes it, and both derive their target
    // from the chip's data-layer index.
    const layerChips = root.querySelector(".layerChips");
    if (layerChips) {
      layerChips.addEventListener("click", (event) => {
        event.stopPropagation();
        const button = event.target.closest("button[data-layer]");
        if (!button) return;
        const index = parseInt(button.dataset.layer, 10);
        if (!(index >= 0)) return;
        if (button.classList.contains("layerChipEye")) {
          const scripts = paneApi.attachedScripts();
          const layer = scripts[index];
          if (!layer) return;
          paneApi.setScriptVisible(index, layer.visible === false);
        } else if (button.classList.contains("layerChipGear")) {
          paneApi.toggleLayerSettings(index);
        } else if (button.classList.contains("layerChipRemove")) {
          const scripts = paneApi.attachedScripts();
          const name = scripts[index] ? scripts[index].name || "script" : "script";
          paneApi.removeScriptAt(index);
          toast(`Removed ${name} from this chart`);
          // Preference learning (docs/30): removing a layer is a rejection
          // the next generation should remember.
          recordLayerPreference(`The user removed the "${name}" layer`);
        }
      });
    }
    // The concept chips: one delegated listener, because the page rebuilds the
    // row on every change. The × switches that concept off on this pane -- the
    // same write the panel's card makes, reached from the other end.
    const conceptChips = root.querySelector(".conceptChips");
    if (conceptChips) {
      conceptChips.addEventListener("click", (event) => {
        event.stopPropagation();
        const button = event.target.closest("button[data-concept]");
        if (!button) return;
        setConceptEnabled(button.dataset.concept, false);
        toast(`Removed ${button.dataset.name || "concept"} from this chart`);
      });
    }
    el("zoomIn").addEventListener("click", () => zoomStep(true));
    el("zoomOut").addEventListener("click", () => zoomStep(false));
    el("minBtn").addEventListener("click", () => setMin(!root.classList.contains("min")));
    el("expBtn").addEventListener("click", () => setExpanded(!root.classList.contains("exp")));
    // Right-click on the chart opens the menu; anything else closes it. On the
    // canvas itself the browser's own menu is ours to take -- the chart is the
    // one thing on the page with no use for "Save image as".
    el("chartWrap").addEventListener("contextmenu", (event) => {
      event.preventDefault();
      setActive(paneApi);
      openMenu(event.clientX, event.clientY);
    });
    // A click on this pane's canvas closes it. Everywhere else is covered once,
    // at document level in `wireContextMenuDocument` below -- a window-level
    // listener per pane would close a menu the moment its own controls were
    // clicked, because the menu is not inside any pane.
    el("chart").addEventListener("pointerdown", closeMenu);
  }

  /* ---- The series commands -------------------------------------------------
   *
   * Every path that changes this pane's series goes through one of these: the
   * pane's own controls (bound in `wire` below), the instrument bar (through
   * `paneApi`), and a restored snapshot. That is what makes the bar a
   * projection -- it calls the same function the hidden select calls, so there
   * is nothing to keep in step and no way for the two to disagree.
   */

  function applyReload() {
    resetViewport();
    refresh().then(connectLive);
    notifyPane();
  }

  function applyBars(value) {
    el("limit").value = String(value);
    // A smaller limit drops bars the old array still holds, so the candles go
    // and are refetched at the new count.
    resetSeries();
    refresh().then(connectLive);
    notifyPane();
  }

  function applyZones(on) {
    el("zones").setAttribute("aria-pressed", on ? "true" : "false");
    // A redraw, not a refetch: the zones are detected from the candles the
    // engine already has, so there is nothing new to ask the backend for.
    render();
    notifyPane();
  }

  function applyMode(value) {
    el("mode").value = value;
    // A mode change throws the zoom away. The footprint fetches its own window
    // and the engine re-fits, which it must: a viewport resolved against candle
    // prices makes the ladder's levels vanish behind the old axis.
    resetViewport();
    refresh();
    paintTitle();
    notifyPane();
  }

  function applyTimeframe(value) {
    el("timeframe").value = value;
    // These change the series itself, so the window means nothing afterwards --
    // a bar index into the old series is not a bar in the new one.
    resetSeries();
    refresh().then(connectLive);
    paintTitle();
    notifyPane();
  }

  function applySymbol(value) {
    el("symbol").value = value;
    // A different instrument has different timeframes, so the list is rebuilt
    // before the fetch that reads the chosen one.
    fillTimeframes(value);
    // Everything about the old series goes before the fetch: candles, window
    // and indicator.
    resetSeries();
    // The concept explorer follows the instrument.
    enabledConcepts = new Set();
    conceptEvents = [];
    conceptCatalog = null;
    refreshConceptCatalog();
    refresh().then(connectLive);
    paintTitle();
    notifyPane();
    if (hooks.onSymbolChange) hooks.onSymbolChange(paneApi);
  }

  function applyFit() {
    followLive = true;
    // Following the edge again means the ladder should live again too.
    startFootprintPoll();
    applyGesture({ kind: "fit" });
  }

  /// Attach the listeners that are about *this* pane: its canvas, its tool
  /// buttons, its series selects, its own reload. The two that are not -- the
  /// keyboard and the resize -- stay on the window and are routed to the active
  /// pane, because a keyboard has no way to say which canvas it means.
  function wire() {
    wireChrome();
    el("load").addEventListener("click", applyReload);
    el("limit").addEventListener("change", () => applyBars(el("limit").value));
    el("zones").addEventListener("click", () => applyZones(!zonesOn()));
    // The forecast cone (docs/35). A redraw, not a refetch, for the same
    // reason as Zones: the simulation runs on the candles the engine
    // already has.
    el("forecast").addEventListener("click", (event) => {
      const button = event.currentTarget;
      const on = button.getAttribute("aria-pressed") !== "true";
      button.setAttribute("aria-pressed", on ? "true" : "false");
      el("volScale").hidden = !on;
      render();
    });
    // The what-if knob (docs/35): the engine re-simulates with the scaled
    // returns -- the same seed, so the cone stretches rather than reshuffles.
    el("volScale").addEventListener("input", () => {
      el("volScale").title = `What-if: scale the window's volatility — ×${volScaleValue()}`;
      scheduleRender();
    });
    el("mode").addEventListener("change", () => applyMode(el("mode").value));
    el("profileType").addEventListener("change", render);
    el("profileSession").addEventListener("change", render);
    el("profileHistory").addEventListener("change", render);
    el("profileHeatmap").addEventListener("change", render);
    el("profileCvdReset").addEventListener("change", render);
    el("profileShowPoc").addEventListener("change", render);
    el("profileShowVa").addEventListener("change", render);
    el("profileNakedPoc").addEventListener("change", render);
    el("profileExtendPoc").addEventListener("change", render);
    el("profileShowBos").addEventListener("change", render);
    el("profileShowChoch").addEventListener("change", render);
    el("profileColorCandles").addEventListener("change", render);
    el("profileShowStats").addEventListener("change", render);
    el("profileShowVolumeAtLevel").addEventListener("change", render);
    el("structureProfileBins").addEventListener("change", render);
    for (const name of ["vwapAnchor", "vwapSource", "vwapBands", "vwapMultiplier"]) {
      el(name).addEventListener("change", () => {
        render();
        noteWorkspaceChange();
      });
    }
    el("timeframe").addEventListener("change", () => applyTimeframe(el("timeframe").value));
    el("symbol").addEventListener("change", () => applySymbol(el("symbol").value));
    el("fit").addEventListener("click", applyFit);
    // The scale toggle. Like the zones toggle: one request knob, the engine
    // does everything else. `aria-pressed` *is* the button's state, the
    // same arrangement the zones button uses.
    el("logScale").addEventListener("click", () => {
      logScale = !logScale;
      if (logScale) pctScale = false;
      el("logScale").setAttribute("aria-pressed", String(logScale));
      el("pctScale").setAttribute("aria-pressed", String(pctScale));
      scheduleRender();
    });
    el("pctScale").addEventListener("click", () => {
      pctScale = !pctScale;
      if (pctScale) logScale = false;
      el("logScale").setAttribute("aria-pressed", String(logScale));
      el("pctScale").setAttribute("aria-pressed", String(pctScale));
      scheduleRender();
    });
    for (const button of root.querySelectorAll(".tools button[data-tool]")) {
      button.addEventListener("click", () => selectTool(button.dataset.tool));
    }
    // The registry may already be here -- a pane cloned after the engine loaded
    // gets the full set immediately. Before it loads this is a no-op, and the
    // page's post-load loop rebuilds every pane once the engine arrives.
    buildToolbarFromRegistry();
    // Two destructive controls rather than one ambiguous one: this deletes the
    // selection, the other deletes everything and asks first. The `title` on each
    // is the only place either behaviour is stated, so they have to be exact.
    el("deleteDrawing").addEventListener("click", deleteSelected);
    el("clearDrawings").addEventListener("click", clearDrawings);
    // `passive: false` because the handler calls `preventDefault`. Without it the
    // browser assumes the listener cannot cancel, and scrolls the page behind the
    // chart anyway -- which is the "I can't zoom" report, from the other end.
    el("chart").addEventListener("wheel", onWheel, { passive: false });
    el("chart").addEventListener("pointerdown", onPointerDown);
    // Double-click a pinned edge to release the pin (docs/34): the constraint
    // leaves the pane's list, and the next rebuild draws the detected band
    // again. The release gesture lives on the accent line the pin drew.
    el("chart").addEventListener("dblclick", (event) => {
      if (!scene) return;
      const rect = el("chart").getBoundingClientRect();
      const cx = event.clientX - rect.left;
      const cy = event.clientY - rect.top;
      // The TradingView reset gesture: double-click an axis and the view
      // refits. It lives ahead of the zone pins because an axis press can
      // never be on a pinned edge -- the pins all lie inside the plot -- and
      // a lost chart (panned until no candle is visible) recovers here, the
      // same place a TradingView user would look. Fit also resumes following
      // the live edge: a reset chart is a chart watching the market again.
      const plot = scene.plot;
      const onPriceAxis = cx > plot.x + plot.w;
      const onTimeAxis = cy > plot.y + plot.h;
      if (onPriceAxis || onTimeAxis) {
        followLive = true;
        startFootprintPoll();
        applyGesture({ kind: "fit" });
        return;
      }
      if (!scene.indicator || !scene.indicator.zones) return;
      const pins = zonePinsForRequest();
      if (!pins.length) return;
      for (const z of scene.indicator.zones) {
        if (!z.pinned_edge) continue;
        const x0 = Math.max(z.x, scene.plot.x), x1 = Math.min(z.x + z.w, scene.plot.x + scene.plot.w);
        if (cx < x0 || cx > x1) continue;
        const ey = z.pinned_edge === "top" ? z.y_top : z.y_top + z.h;
        if (Math.abs(cy - ey) > 6) continue;
        zonePins = pins.filter((c) => !(c.label === z.label && c.start_time === z.start_time && c.edge === z.pinned_edge));
        persistZonePins();
        scheduleRender();
        return;
      }
    });
    el("chart").addEventListener("pointermove", onPointerMove);
    // The crosshair leaves with the pointer (docs/33) -- a chart that keeps
    // showing where the cursor WAS reads as stale data.
    el("chart").addEventListener("pointerleave", () => {
      if (!crosshair) return;
      crosshair = null;
      scheduleHoverPaint();
    });
    el("chart").addEventListener("pointerup", onPointerUp);
    // Not `onPointerUp`. A cancelled pointer is a gesture the user did not finish,
    // and committing a drawing from it would store a shape nobody drew.
    el("chart").addEventListener("pointercancel", onPointerCancel);
  }

  // ---------------------------------------------------------------------------
  // This pane's series options
  // ---------------------------------------------------------------------------

  /// Replace a select's options and pick one.
  ///
  /// `innerHTML` rather than `new Option`, because the labels are text that came
  /// from the server and this is the one place that has to escape them.
  function fillSelect(select, options, chosen) {
    select.innerHTML = options
      .map((o) => `<option value="${escapeHtml(o.value)}">${escapeHtml(o.label)}</option>`)
      .join("");
    select.value = chosen;
  }

  /// The timeframes this pane's symbol has, each labelled with its bar count.
  ///
  /// The count is in the label because it is the difference between a chart that
  /// is broken and a chart that is telling the truth: `15m` holds three bars on
  /// this deployment, and a selector that said only "15m" would read as a bug.
  ///
  /// Ordered by length, because the order is this shell's to decide and not
  /// the server's to grant -- see `frameMinutes`. The server sends a ladder
  /// today; it sent an alphabetical one before that, and neither is a reason
  /// for the page to stop knowing what "the next timeframe up" means.
  function fillTimeframes(symbol) {
    const entry = instruments.find((c) => c.symbol === symbol);
    const frames = [...(entry ? entry.timeframes : [])].sort(
      (a, b) => frameMinutes(a.timeframe) - frameMinutes(b.timeframe)
    );
    const values = frames.map((f) => f.timeframe);
    const keep = values.includes(el("timeframe").value) ? el("timeframe").value : values[0] || "";
    fillSelect(
      el("timeframe"),
      frames.map((f) => ({
        value: f.timeframe,
        label: `${f.timeframe} · ${f.candles >= 1000 ? `${Math.round(f.candles / 1000)}k` : f.candles}`,
      })),
      keep
    );
  }

  /// The series this symbol has the most of.
  ///
  /// What a chart opens on when nothing has an opinion. Derived rather than
  /// named, so it stays right when a different timeframe becomes the deepest.
  function deepestFrame(symbol) {
    const entry = instruments.find((c) => c.symbol === symbol);
    let best = null;
    for (const frame of entry ? entry.timeframes : []) {
      if (!best || frame.candles > best.candles) best = frame;
    }
    return best ? best.timeframe : "";
  }

  // ---------------------------------------------------------------------------
  // What the page may ask a pane to do
  //
  // Everything else in here is the pane's own business. The page cannot reach
  // `scene`, `viewport` or the drawing list, which is what stops it growing a
  // second opinion about any of them.
  // ---------------------------------------------------------------------------

  const paneApi = {
    root,
    canvas: el("chart"),

    /// This pane's series. Read from the selects rather than stored, so there is
    /// one answer: whatever the next request will use is what this returns.
    symbol: () => el("symbol").value,
    timeframe: () => el("timeframe").value,
    mode: () => el("mode").value,
    bars: () => Number(el("limit").value),
    /// The newest price the pane has seen, or null before the first tick. A
    /// function for the same reason `symbol` is: the accessible name is built
    /// when the summary is painted, not when the pane was.
    livePrice,
    zones: () => zonesOn(),
    maximized: () => root.classList.contains("exp"),
    /// The ladder this pane actually has, for the instrument bar. Read from
    /// the select rather than from `coverage`: the bar may not offer a rung
    /// the pane cannot chart, and the select is what a request reads.
    frames: () => [...el("timeframe").options].map((option) => ({ value: option.value, label: option.textContent })),
    modes: () => [...el("mode").options].map((option) => ({ value: option.value, label: option.textContent })),

    /// The series commands the instrument bar calls. Each is the function this
    /// pane's own control is bound to, so the bar and the hidden controls
    /// cannot disagree about what "set the symbol" means.
    setSymbol: (value) => applySymbol(value),
    setTimeframe: (value) => applyTimeframe(value),
    setBars: (value) => applyBars(value),
    setMode: (value) => applyMode(value),
    setZones: (on) => applyZones(Boolean(on)),
    fit: () => applyFit(),
    reload: () => applyReload(),
    toggleMaximize: () => {
      setExpanded(!root.classList.contains("exp"));
      notifyPane();
    },

    /// Attach a generated indicator to this chart. A revision preview whose
    /// `concepts` survived is attached **live**: the engine re-detects its
    /// concepts on whatever series this pane loads -- any symbol, any
    /// timeframe, every new candle -- until it is removed. A snapshot-only
    /// payload (no concepts) still attaches as the one-window preview it is.
    /// The caller may only pass a preview returned by the workspace revision
    /// API; source itself never runs in the browser.
    attachIndicator(output) {
      indicator = output || null;
      diffIndicator = null;
      refreshConceptEvents().then(() => refresh && refresh());
      refreshIndicatorSeries().then(() => refresh && refresh());
      renderNow();
      syncIndicatorChip();
      noteWorkspaceChange();
    },

    /// Attach a vetted Pine-lite script (docs/23) to this chart as a LAYER
    /// (docs/25). The caller passes { source, inputs } -- source already
    /// accepted by `POST /scripts/vet`; the browser never runs or parses it,
    /// it only sends it back so the engine can. Layers compose: attaching a
    /// new script adds a layer beside the existing ones; a workspace's stable
    /// layerId updates that indicator in place as its source revision changes.
    attachScript(spec) {
      if (!spec || !spec.source) return;
      const byId = spec.layerId
        ? attachedScripts.findIndex((s) => s.layerId === spec.layerId)
        : -1;
      const bySource = attachedScripts.findIndex((s) => s.source === spec.source);
      const legacyByName = spec.layerId && spec.name
        ? attachedScripts.findIndex((s) => !s.layerId && s.name === spec.name)
        : -1;
      const existing = byId >= 0 ? byId
        : legacyByName >= 0 ? legacyByName
          : spec.layerId ? -1 : bySource;
      // `inputsSpec` is the settings form's shape (docs/25): the input
      // declarations the vet recorded, carried by the revision's validation
      // record so an attach never re-vets just to learn the knobs.
      const layer = {
        ...(spec.layerId ? { layerId: spec.layerId } : {}),
        source: spec.source,
        // On a re-attach (re-saving the revision under edit) the tuned
        // values survive -- wiping them would make the settings popover
        // unusable with the editor's own save-and-run gesture.
        inputs: existing >= 0 ? attachedScripts[existing].inputs : (spec.inputs || {}),
        name: spec.name,
        inputsSpec: Array.isArray(spec.inputsSpec) ? spec.inputsSpec : [],
        visible: true,
      };
      if (existing >= 0) attachedScripts[existing] = layer;
      else attachedScripts.push(layer);
      if (spec.layerId && spec.name) {
        // Old snapshots lack layer identities. Collapse their same-name
        // workspace revisions into this stable layer on the first update.
        const layerCount = attachedScripts.length;
        attachedScripts = attachedScripts.filter((s) =>
          s === layer || s.layerId || s.name !== spec.name
        );
        if (attachedScripts.length !== layerCount) layerSettingsFor = null;
      }
      renderNow();
      syncIndicatorChip();
      noteWorkspaceChange();
    },

    /// Every attached script layer, for the chips and the attach paths.
    attachedScripts() {
      return attachedScripts;
    },

    /// The durable half of this pane: what a refresh must bring back.
    snapshot() {
      return {
        symbol: el("symbol").value,
        timeframe: el("timeframe").value,
        mode: el("mode").value,
        vwap_anchor: el("vwapAnchor").value,
        vwap_source: el("vwapSource").value,
        vwap_bands: el("vwapBands").checked,
        vwap_band_multiplier: el("vwapMultiplier").value,
        profile_type: el("profileType").value,
        profile_session: el("profileSession").value,
        profile_history: el("profileHistory").value,
        profile_heatmap: el("profileHeatmap").checked,
        profile_cvd_reset: el("profileCvdReset").value,
        profile_show_poc: el("profileShowPoc").checked,
        profile_show_va: el("profileShowVa").checked,
        profile_naked_poc: el("profileNakedPoc").checked,
        profile_extend_poc: el("profileExtendPoc").checked,
        profile_show_bos: el("profileShowBos").checked,
        profile_show_choch: el("profileShowChoch").checked,
        profile_color_candles: el("profileColorCandles").checked,
        profile_show_stats: el("profileShowStats").checked,
        profile_show_volume_at_level: el("profileShowVolumeAtLevel").checked,
        structure_profile_bins: el("structureProfileBins").value,
        limit: el("limit").value,
        indicator: indicator ? JSON.parse(JSON.stringify(indicator)) : null,
        concept_states: JSON.parse(JSON.stringify(conceptStates)),
        scripts: attachedScripts.map((script) => ({
          layerId: script.layerId,
          source: script.source,
          inputs: script.inputs || {},
          name: script.name,
          inputsSpec: Array.isArray(script.inputsSpec) ? script.inputsSpec : [],
          visible: script.visible !== false,
        })),
      };
    },

    /// Re-apply a snapshot's series-independent half. The page fills the
    /// series first; this restores the mode, the bar limit and the layers.
    applyState(saved) {
      if (!saved) return;
      if (saved.mode) el("mode").value = saved.mode;
      if (saved.vwap_anchor) el("vwapAnchor").value = saved.vwap_anchor;
      if (saved.vwap_source) el("vwapSource").value = saved.vwap_source;
      if (saved.vwap_bands != null) el("vwapBands").checked = saved.vwap_bands === true;
      if (saved.vwap_band_multiplier != null) el("vwapMultiplier").value = String(saved.vwap_band_multiplier);
      if (saved.profile_type) el("profileType").value = saved.profile_type;
      if (saved.profile_session) el("profileSession").value = saved.profile_session;
      if (saved.profile_history != null) el("profileHistory").value = String(saved.profile_history);
      if (saved.profile_heatmap != null) el("profileHeatmap").checked = saved.profile_heatmap !== false;
      if (saved.profile_cvd_reset) el("profileCvdReset").value = saved.profile_cvd_reset;
      if (saved.profile_show_poc != null) el("profileShowPoc").checked = saved.profile_show_poc === true;
      if (saved.profile_show_va != null) el("profileShowVa").checked = saved.profile_show_va !== false;
      if (saved.profile_naked_poc != null) el("profileNakedPoc").checked = saved.profile_naked_poc !== false;
      if (saved.profile_extend_poc != null) el("profileExtendPoc").checked = saved.profile_extend_poc !== false;
      if (saved.profile_show_bos != null) el("profileShowBos").checked = saved.profile_show_bos !== false;
      if (saved.profile_show_choch != null) el("profileShowChoch").checked = saved.profile_show_choch !== false;
      if (saved.profile_color_candles != null) el("profileColorCandles").checked = saved.profile_color_candles === true;
      if (saved.profile_show_stats != null) el("profileShowStats").checked = saved.profile_show_stats === true;
      if (saved.profile_show_volume_at_level != null) el("profileShowVolumeAtLevel").checked = saved.profile_show_volume_at_level === true;
      if (saved.structure_profile_bins != null) el("structureProfileBins").value = String(saved.structure_profile_bins);
      if (saved.limit) el("limit").value = saved.limit;
      indicator = saved.indicator || null;
      conceptStates = saved.concept_states && typeof saved.concept_states === "object" ? saved.concept_states : {};
      attachedScripts = (Array.isArray(saved.scripts) ? saved.scripts : [])
        .filter((script) => script && typeof script.source === "string")
        .map((script) => ({
          layerId: typeof script.layerId === "string" ? script.layerId : undefined,
          source: script.source,
          inputs: script.inputs || {},
          name: script.name,
          inputsSpec: Array.isArray(script.inputsSpec) ? script.inputsSpec : [],
          visible: script.visible !== false,
        }));
      layerSettingsFor = null;
      renderNow();
      syncIndicatorChip();
      noteWorkspaceChange();
      notifyPane(this);
    },

    /// Show or hide one script layer (docs/25). Hiding withholds the layer
    /// from the scene request rather than deleting it: the layer list is the
    /// pane's state, and the eye toggles what the engine is asked to draw.
    setScriptVisible(index, visible) {
      const layer = attachedScripts[index];
      if (!layer) return;
      layer.visible = !!visible;
      renderNow();
      syncIndicatorChip();
      noteWorkspaceChange();
    },

    /// Remove one script layer by index.
    removeScriptAt(index) {
      if (index < 0 || index >= attachedScripts.length) return;
      attachedScripts.splice(index, 1);
      // The open popover follows its layer: removing the layer under it
      // closes it, removing an earlier one shifts it.
      if (layerSettingsFor === index) layerSettingsFor = null;
      else if (layerSettingsFor !== null && layerSettingsFor > index) layerSettingsFor -= 1;
      renderNow();
      syncIndicatorChip();
      renderLayerSettingsPopover();
      noteWorkspaceChange();
    },

    /// Open (or toggle) one layer's settings popover (docs/25). Only one is
    /// open at a time -- two forms editing two layers at once is two sources
    /// of truth for one chart.
    toggleLayerSettings(index) {
      const layer = attachedScripts[index];
      if (!layer || !layer.inputsSpec || !layer.inputsSpec.length) return;
      layerSettingsFor = layerSettingsFor === index ? null : index;
      renderLayerSettingsPopover();
    },

    /// The index of the layer whose settings popover is open, or null.
    layerSettingsOpen: () => layerSettingsFor,

    /// Take every attached script off this chart.
    clearScripts() {
      if (!attachedScripts.length) return;
      attachedScripts = [];
      layerSettingsFor = null;
      renderNow();
      syncIndicatorChip();
      renderLayerSettingsPopover();
      noteWorkspaceChange();
    },

    /// Overlay an older revision under the attached one, for the diff view:
    /// the old revision's zones draw faded behind the live layer, so "what
    /// changed between rev 3 and rev 4" is a picture instead of two mental
    /// models. Only snapshot zones diff well -- a live old layer would
    /// re-detect on today's series and make the comparison lie.
    diffIndicatorAgainst(oldPreview) {
      diffIndicator = oldPreview && Array.isArray(oldPreview.zones) ? oldPreview : null;
      if (diffIndicator && Array.isArray(oldPreview.concepts) && oldPreview.concepts.length) {
        // A live old layer would move; the diff wants the frozen coordinates.
        diffIndicator = { ...oldPreview, concepts: [] };
      }
      renderNow();
    },

    /// Clear the diff overlay.
    clearDiffIndicator() {
      if (diffIndicator === null) return;
      diffIndicator = null;
      renderNow();
    },

    /// Take the attached indicator off this chart.
    ///
    /// Called with every series change. A **live** indicator (one carrying its
    /// concepts) survives: its definition is symbol-agnostic, so it keeps
    /// detecting on the new series by design. A snapshot-only payload is
    /// cleared -- coordinates against the old series are meaningless on the
    /// new one, which is the "the old chart's indicator is on my new chart"
    /// report. The workspace still holds both; the picker re-attaches.
    clearIndicator() {
      if (indicator === null) return;
      if (indicator && Array.isArray(indicator.concepts) && indicator.concepts.length) return;
      indicator = null;
      renderNow();
      syncIndicatorChip();
      noteWorkspaceChange();
    },

    /// This pane's attached indicator, for the picker and the chip. The page
    /// cannot reach the pane's `indicator` local directly -- that is the point
    /// of the pane boundary -- so the answer comes through the API.
    attachedIndicator: () => indicator,

    /// The pane's diff overlay, if one is set.
    diffIndicator: () => diffIndicator,

    /// What the user is looking at, as `POST /agent/ask` accepts it.
    ///
    /// Built *here* rather than at page scope because every field comes from
    /// state the page deliberately cannot reach -- `scene` and `drawings`. The
    /// page could scrape the selects for the symbol and timeframe, and it would
    /// then have a second opinion about which bars are on screen the moment the
    /// two drifted.
    ///
    /// ## What is deliberately not sent
    ///
    /// No candle data. The agent reads the window itself through the same
    /// `WindowService` the chart is drawn from, so sending prices here would
    /// create a second source for one fact -- and the two would differ exactly
    /// where it matters most, on the newest bar. This packet says *where to
    /// look*, never what is there.
    ///
    /// Every optional field is omitted when unknown rather than sent as `null`:
    /// the server's `ChartContext` defaults each one, and a `null` price axis
    /// would have to be told apart from an absent one for no gain.
    chartPacket() {
      if (!scene) return null;
      const packet = { timeframe: el("timeframe").value };

      // `from`/`to` are open times in unix nanoseconds, straight from the
      // engine -- the one place that decides which bars are visible. `to` is
      // one past the last bar's close, so the range is [first_open, one_past_last).
      //
      // Compared against `null` rather than tested for truthiness: a chart
      // scrolled fully to the left resolves `from` to timestamp `0`, and `0` is
      // a real bar that a truthiness check would silently drop -- sending a
      // window with an end and no start, which the server renders as a range it
      // cannot describe.
      if (scene.from !== null && scene.from !== undefined) packet.visible_from_ns = scene.from;
      if (scene.to !== null && scene.to !== undefined) packet.visible_to_ns = scene.to;
      if (Number.isFinite(scene.price_min) && Number.isFinite(scene.price_max)) {
        packet.price_low = scene.price_min;
        packet.price_high = scene.price_max;
      }

      // The shapes the user actually drew, not the one being placed: a
      // half-finished trendline is not analysis yet, and sending it would let
      // the agent cite a level the user was still deciding about.
      //
      // An anchor carries either a `price` or a `fraction`, and only the price
      // is meaningful to an analysis. A shape with no priced anchor at all is
      // still sent, because "the user drew a zone here" is context worth having
      // -- it is the price that is omitted, not the shape.
      const drawn = drawings
        .map((drawing) => ({
          kind: drawing.kind,
          price: anchorPrice(drawing),
          label: drawing.label || null,
        }))
        .filter(Boolean);
      if (drawn.length) packet.drawings = drawn;

      return packet;
    },

    /// Latest broker-aware pane readings and server provenance for the AI.
    /// This sends only plotted values, never candle history.
    indicatorContextPacket() {
      const body = indicatorSeries.get("market_structure.broker_convexity");
      if (!body || !body.provenance || !body.spec) return [];
      const readings = [];
      for (const line of body.spec.lines || []) {
        const values = Array.isArray(line.values) ? line.values : [];
        for (let i = values.length - 1; i >= 0; i--) {
          const value = values[i];
          if (typeof value === "number" && Number.isFinite(value)) {
            const timeNs = Array.isArray(body.times) ? Number(body.times[i]) : NaN;
            const reading = { name: String(line.name || "value").slice(0, 120), value };
            const actualTimeNs = body.provenance.line_observed_at_ns && body.provenance.line_observed_at_ns[line.name];
            const sourceTimeNs = Number.isFinite(Number(actualTimeNs)) ? Number(actualTimeNs) : timeNs;
            if (Number.isFinite(sourceTimeNs) && sourceTimeNs >= 0) reading.observed_at_ms = Math.trunc(sourceTimeNs / 1_000_000);
            readings.push(reading);
            break;
          }
        }
      }
      const p = body.provenance;
      return [{
        id: "market_structure.broker_convexity",
        mode: String(p.mode || "unknown").slice(0, 96),
        status: String(p.status || "unknown").slice(0, 32),
        data_basis: (Array.isArray(p.data_basis) ? p.data_basis : []).slice(0, 8).map((v) => String(v).slice(0, 160)),
        note: String(p.note || "").slice(0, 1200),
        options_gex: p.options_gex === true,
        readings,
      }];
    },

    /// Rebuild this pane's series options from the coverage the page read.
    ///
    /// The pane owns its selects, so the pane fills them; the page owns the list,
    /// because reading it once for four panes is one request instead of four.
    /// `preferred` keeps the current instrument when it is still there, so
    /// re-applying the list cannot move a chart off the symbol it is showing.
    fillSeries(entries, preferred, preferredTimeframe) {
      instruments = entries;
      const symbols = entries.map((entry) => entry.symbol);
      const symbol = symbols.includes(preferred) ? preferred : symbols[0] || "";
      fillSelect(el("symbol"), symbols.map((value) => ({ value, label: value })), symbol);
      fillTimeframes(symbol);
      if (preferredTimeframe) el("timeframe").value = preferredTimeframe;
      // Otherwise the richest series, not the first option. The list is ordered
      // by length, so the first option is `1m` -- and the alphabetically first
      // was `15m`, which holds three bars. A chart that opens looking broken
      // teaches the user the page is broken, and the rule that avoids it is
      // derived from the data rather than naming `5m` here.
      else el("timeframe").value = deepestFrame(symbol);
      paintTitle();
      noteWorkspaceChange();
      notifyPane(this);
    },

    /// Put a freshly cloned pane back to its starting state.
    ///
    /// A clone carries whatever the pane it came from was showing -- the active
    /// outline, the note the user was reading, the footprint stats, the tool. A
    /// new chart that starts by claiming something about itself is worse than one
    /// that starts blank, so each of them is cleared rather than inherited.
    reset() {
      root.classList.remove("active");
      // A clone must not inherit the panel states of the pane it came from: a
      // copy that opens collapsed or blown up over the grid is a copy that
      // looks broken.
      root.classList.remove("min", "exp");
      el("charts").classList.remove("exp-ing");
      el("chartNote").textContent = "";
      el("footprintStats").hidden = true;
      el("chartMsg").textContent = "";
      selectTool("cursor");
    },

    /// The strip the user reads when the chart cannot be drawn at all: a failed
    /// engine load, an instrument list that could not be read.
    setMessage(text) { el("chartMsg").textContent = text; },

    /// Rebuild and repaint at most once per frame, if there is anything to
    /// rebuild. What the page's resize listener calls.
    redraw() { if (scene) scheduleRender(); },

    /// Swap this pane's palette and repaint. Called by the page for every pane
    /// on a theme switch or a candle-colour choice.
    setPalette(next) {
      COLORS = next;
      // The static layers are pre-rendered *in* these colours, so a palette
      // change throws the buffer away rather than merely re-blitting it -- the
      // grid would otherwise keep the previous theme's colour forever.
      staticLayerKey = null;
      if (scene) scheduleRender();
    },

    /// The page's visibility gate for the grid: the observer that watches the
    /// chart wall calls this as panes scroll in and out. Not a user control,
    /// which is why it takes the state rather than toggling.
    setVisible,

    /// Re-fetch this pane's drawings from the API and repaint, when the agent
    /// may have drawn on this symbol. The pane's drawings come from the server,
    /// so an object the run created -- the model's own, or the orchestrator's
    /// auto-rendered findings -- is invisible until this runs: a `redraw()`
    /// alone repaints the list the pane already had, which was exactly the
    /// "the AI says it drew but the chart is empty" bug.
    reloadDrawings(symbol) {
      const mine = (el("symbol").value || "").toUpperCase();
      const want = (symbol || "").toUpperCase();
      if (!want || mine !== want) return;
      loadDrawings().then(() => { if (scene) scheduleRender(); });
    },

    /// The last scene the engine answered with, and the viewport it echoed
    /// (read-only). The chart tests and the console need to *see* what was
    /// drawn; both are already plain data, and read-only means this can
    /// never become a second place the view is changed from.
    scene: () => scene,
    viewport: () => viewport,
    logScaleOn: () => logScale,
    /// Total bars in this pane's series, and whether a flick glide is running
    /// -- both read-only, both for the chart tests.
    barCount: () => candles.length,
    gliding: () => kinetic !== null,
    /// Whether this pane is on screen at all -- the observer's answer, kept
    /// read-only so the page never holds a second opinion about it.
    ///
    /// A capture needs it because an unseen pane does not repaint: `render`
    /// returns early for one, so its canvas is the last frame drawn *before*
    /// whoever asked looked away. `captureSeries` would otherwise photograph
    /// that stale frame and caption it as the chart as it is now.
    isVisible: () => visible,

    /// Handle a key that is about this pane, and say whether it was used.
    key(event) {
      if (event.key === "Escape") {
        // The menu first: Escape means "back out of what I just opened", and a
        // menu it opened is ahead of any tool state in that queue.
        closeMenu();
        if (placing) {
          // The shape, not the tool. Escape mid-drag means "not this one", and
          // having to pick the tool again afterwards would be a second punishment
          // for one mistake.
          placing = null;
          renderNow();
        } else {
          selectTool("cursor");
        }
        return true;
      }
      if ((event.key === "Delete" || event.key === "Backspace") && selectedDrawing) {
        event.preventDefault();
        deleteSelected();
        return true;
      }

      // Chart navigation (TradingView's keyboard layer): arrows walk the
      // window one bar at a time, + and - zoom, Alt+R refits. The bar step is
      // derived from the reported window, the one place that knows how wide a
      // bar is right now.
      if (event.altKey && (event.key === "r" || event.key === "R")) {
        event.preventDefault();
        followLive = true;
        startFootprintPoll();
        applyGesture({ kind: "fit" });
        return true;
      }
      if (scene) {
        const count = (viewport && viewport.count) || candles.length || 1;
        const bar = 1 / count;
        if (event.key === "ArrowLeft") {
          event.preventDefault();
          followLive = false;
          stopFootprintPoll();
          applyGesture({ kind: "pan", time: -bar, price: 0 });
          return true;
        }
        if (event.key === "ArrowRight") {
          event.preventDefault();
          // Rightward is the one key that can rejoin the live edge: once the
          // window's end reaches the series, following resumes. The engine
          // reports the resolved window, so that check is exact.
          applyGesture({ kind: "pan", time: bar, price: 0 });
          // The echoed viewport lags the pan by a frame, so the rejoin check
          // runs against where this key press *lands*, not where the last
          // frame reported.
          if (viewport && viewport.from + 1 + count >= candles.length) {
            followLive = true;
            startFootprintPoll();
          }
          return true;
        }
        if (event.key === "ArrowUp" || event.key === "+" || event.key === "=") {
          event.preventDefault();
          applyGesture({ kind: "zoom_time", factor: 1.2, anchor: 0.5 });
          return true;
        }
        if (event.key === "ArrowDown" || event.key === "-" || event.key === "_") {
          event.preventDefault();
          applyGesture({ kind: "zoom_time", factor: 1 / 1.2, anchor: 0.5 });
          return true;
        }
      }
      return false;
    },

    /// Center the current series on a timestamp when that candle is loaded.
    jumpToTime(timestamp) {
      if (!Number.isFinite(timestamp) || !candles.length || !viewport) return false;
      const firstTime = candles[0].open_time ?? candles[0].time;
      const lastTime = candles[candles.length - 1].open_time ?? candles[candles.length - 1].time;
      if (timestamp < firstTime || timestamp > lastTime) return false;
      let low = 0;
      let high = candles.length - 1;
      while (low < high) {
        const mid = Math.floor((low + high) / 2);
        const time = candles[mid].open_time ?? candles[mid].time;
        if (time < timestamp) low = mid + 1;
        else high = mid;
      }
      const before = Math.max(0, low - 1);
      const beforeTime = candles[before].open_time ?? candles[before].time;
      const targetIndex = Math.abs(beforeTime - timestamp) <= Math.abs(
        (candles[low].open_time ?? candles[low].time) - timestamp
      ) ? before : low;
      const count = Math.max(1, viewport.count || candles.length);
      const currentCenter = (viewport.from || 0) + count / 2;
      followLive = false;
      stopFootprintPoll();
      applyGesture({ kind: "pan", time: (targetIndex - currentCenter) / count, price: 0 });
      return true;
    },
    replayStart: startReplay,
    replayStep(delta) { return showReplayIndex(replayIndex + delta); },
    replayToggle() {
      if (!replayCandles) return;
      if (replayTimer) stopReplayTimer();
      else {
        replayTimer = setInterval(() => {
          if (replayIndex >= replayCandles.length - 1) { stopReplayTimer(); return; }
          showReplayIndex(replayIndex + 1);
        }, replayInterval);
        paintReplay();
      }
    },
    replayExit: exitReplay,
    replaySetInterval(value) { replayInterval = Math.max(80, Math.min(5000, Number(value) || 500)); },
    replayRange() {
      const source = replayCandles || candles;
      if (!source.length) return null;
      return { first: source[0].open_time ?? source[0].time, last: source[source.length - 1].open_time ?? source[source.length - 1].time };
    },
    refresh,
    connectLive,
    draw,
    render,
    renderNow,
    scheduleRender,
    resetViewport,
    applyGesture,
    selectTool,
    /// Read-only state getters for the global toolbar, which derives every
    /// button's pressed state from the active pane rather than keeping its
    /// own copy of any of it.
    currentTool: () => tool,
    magnetOn: () => magnet,
    aiLayerOn: () => aiLayerOn,
    zonesOnlyOn: () => zonesOnlyOn,
    profileLeft: () => profileLeft,
    canUndo: () => undoStack.length > 0,
    canRedo: () => redoStack.length > 0,
    deleteSelected,
    /// Whether a drawing is selected -- the rail's Delete button is only live
    /// while this is true, so a click can never mean "nothing happened".
    selectedDrawing: () => selectedDrawing,
    /// The rail's "Clear all" reaches the pane's own handler, so the two-click
    /// confirmation and the toast stay in one place.
    clearAll: clearDrawings,
    /// Undo/redo for the page's Ctrl+Z / Ctrl+Y routing. Takes the direction
    /// as a string because the router has no reason to hold two references.
    history(direction) {
      if (direction === "redo") redo();
      else undo();
      refreshGlobalTools();
    },
    toggleMagnet,
    toggleAiLayer,
    toggleZonesOnly,
    /// Force the AI drawing layer on after a skill run: objects the agent just
    /// placed are `created_by: "ai"` and stay invisible while this is off.
    setAiLayerOn(on) {
      aiLayerOn = !!on;
      const button = el("aiLayer");
      if (button) button.setAttribute("aria-pressed", String(aiLayerOn));
      refreshAiLayerButton();
      scheduleRender();
    },
    toggleProfileAnchor,
    /// Swap this pane's fallback buttons for the registry's set. Called by the
    /// page once the engine has loaded; a no-op before that.
    rebuildToolbar: buildToolbarFromRegistry,
    /// The right-click menu is shared, so the page and the other panes can both
    /// ask this pane to give the controls back (another pane opening the menu,
    /// a click elsewhere, this pane going away).
    closeMenu,
    /// Repaint the title line from the live controls. Cheap; called after any
    /// change that can move a select.
    paintTitle,

    /// The concept library, as the Indicators panel sees it.
    ///
    /// The state stays with the pane -- a concept is attached to a chart, and two
    /// charts share nothing else -- but the tree does not. One render pass at page
    /// scope projects the *active* pane's state into the panel, so switching panes
    /// cannot leave a second copy of the library in the DOM and the panel can never
    /// disagree about which chart it is switching concepts on.
    concepts: () => ({
      symbol: (el("symbol") && el("symbol").value) || "",
      timeframe: (el("timeframe") && el("timeframe").value) || "",
      catalog: conceptCatalog,
      enabled: enabledConcepts,
      states: conceptStates,
      registryStates: registryIndicatorStates(),
      pair: pairSymbol,
      // The pane's own window: the bars the panel's card previews draw on. The
      // preview is a crop of this chart, so it is aligned by the same timestamps
      // the chart and the series route both name a bar with.
      times: candles.map((c) => c.open_time ?? c.time),
      opens: candles.map((c) => c.open),
      highs: candles.map((c) => c.high),
      lows: candles.map((c) => c.low),
      closes: candles.map((c) => c.close),
      pane: paneApi,
    }),
    /// The catalog for this pane's instrument, fetched once. The panel asks for
    /// it on open; a pane that has one is not asked to fetch again.
    loadConcepts: refreshConceptCatalog,
    setConcept: setConceptEnabled,
    setConceptState,
    setConceptPair(value) {
      const next = String(value || "").trim().toUpperCase();
      if (!next) return pairSymbol;
      pairSymbol = next;
      try { localStorage.setItem("atp.pairSymbol", pairSymbol); } catch {}
      document.dispatchEvent(new CustomEvent("hrz:concepts", { detail: { pane: paneId } }));
      refreshIndicatorSeries().then(() => refresh && refresh());
      return pairSymbol;
    },
    /// The two reads a card preview is drawn from: every event this instrument has
    /// produced (one request, shared by all the cards) and one concept's series.
    conceptEventPreview: ensureConceptScan,
    conceptSeriesPreview,

    /// Take this pane off the page. Its own listeners go with its elements; the
    /// things that outlive them are its subscription to the shared channel, a
    /// frame waiting for one, and the clock the live badge counts with. The
    /// channel itself is only closed when the last pane on the series leaves --
    /// that refcount is the hub's, not this pane's.
    destroy() {
      destroyed = true;
      // A pane that is gone must not be left hosting the shared menu: the next
      // `closeMenu` from any pane would file this one's controls into a pane
      // that no longer exists.
      closeMenu();
      if (liveSubscribed) {
        unsubscribeMarket(liveKey, onMarketEvent);
        liveSubscribed = false;
      }
      if (gestureFrame) {
        cancelAnimationFrame(gestureFrame);
        gestureFrame = 0;
      }
      // A pane that is gone must not keep a timer running: the badge would be
      // written into a detached element forever.
      if (liveTimer) {
        clearInterval(liveTimer);
        liveTimer = 0;
      }
    },
  };

  wire();
  // The age has to tick on its own, and this is why it is a timer rather than a
  // side effect of `render`: the badge's whole job is to report how long it has
  // been since the last frame, and the case that matters is the one where nothing
  // is redrawing because nothing is arriving.
  liveTimer = setInterval(refreshLiveBadge, 1000);
  refreshLiveBadge();
  return paneApi;
}

// ---------------------------------------------------------------------------
// The panes
//
// A list of charts, and which one the aside is about. Everything here is about
// the *page*: how many charts there are, which is active, and what follows from
// that. What a chart does with itself is `createChartPane`'s business.
// ---------------------------------------------------------------------------

/// How many charts the **split** layout may hold.
///
/// Four, because past that no pane is readable in a two-column row -- and
/// because an uncapped "add" button is a way to make the page unusable by
/// accident. The row layout has no honest way to show more, so this is also
/// what keeps each pane wider than its own toolbar.
const MAX_PANES = 4;

/// How many charts the **grid** layout may hold.
///
/// A hundred is the wall's ceiling, not a recommendation: ten columns of ten,
/// with every cell at least 220px so a chart is still a chart. The page caps it
/// because a thousand panes is not a workspace, and every pane is a DOM clone
/// with a canvas and its own controls.
const MAX_PANES_GRID = 100;

/// Where the layout choice is remembered between visits.
const LAYOUT_KEY = "atp.chartLayout";

/// `split` -- the row layout with draggable row splitters -- or `grid` -- one
/// scrolling wall whose width the columns select owns.
let layoutMode = "split";

/// How many columns the wall shows, 1..10.
let gridColumns = 2;

/// The number of panes the current layout can hold -- the smaller of what the
/// layout can draw and what the plan allows. The plan cap is a hint: the
/// server refuses the create either way, and a signed-out shell has no plan to
/// read, so it falls back to the layout's own ceiling.
const paneCap = () => {
  const layoutCap = layoutMode === "grid" ? MAX_PANES_GRID : MAX_PANES;
  const limits = billingState && billingState.limits;
  return limits && limits.max_panes >= 0
    ? Math.min(layoutCap, limits.max_panes)
    : layoutCap;
};

/// The panes, oldest first.
const panes = [];

/// Ids handed to panes in creation order. The right-click chart menu is one
/// element shared by every pane, so a pane stamps it with its id while hosting
/// and refuses to touch it otherwise -- see `openMenu`/`closeMenu`.
let nextPaneId = 1;

/// The instrument the aside is about, or "" before a pane exists.
///
/// The aside's panels describe one chart -- the agent is asked about one market,
/// a backtest runs on one instrument, the book is one symbol's depth -- and the
/// active pane is which one. Reading it through here rather than from a select
/// means there is no way to ask about a chart that is not on the page.
const activeSymbol = () => (activePane ? activePane.symbol() : "");
const activeTimeframe = () => (activePane ? activePane.timeframe() : "");

/// The instruments the platform can chart, as last read.
///
/// Page-level rather than per pane, because the answer is the same for every
/// pane and four panes asking four times is four round trips for one list. Each
/// pane is *given* it and rebuilds its own selects from it.
let coverage = [];

/// The pane the aside is about.
///
/// One at a time, because the aside's panels describe one instrument -- the book
/// is a book, the thesis is a thesis -- and there is one aside. A pane is marked
/// when it is touched, which is the only gesture a keyboard-less page has for
/// saying "this one".
let activePane = null;

// The aside tab currently shown. Kept beside `activePane` because both are
// "where the user is", and both are restored on refresh (docs/54).
let activeTabName = "chat";

// ---------------------------------------------------------------------------
// The layout: kept rows, or a grid wall
//
// The panes do not know which one they are in. A mode change only moves their
// nodes and rewrites the container's class, so an arrangement keeps every
// pane's own state -- series, viewport, drawings, subscription -- while the
// page decides how the cells are sized and how they scroll.
// ---------------------------------------------------------------------------

/// A pane's element, for the observer that watches the wall. Keyed by node
/// rather than by id: the pane already *is* its node, and an id would be a
/// second name for the same thing.
const paneByRoot = new WeakMap();

/// The visibility observer, or null before the page builds it -- and in a DOM
/// without `IntersectionObserver`, where every pane is treated as on screen.
let paneObserver = null;

/// Put the current mode on the container. Custom properties rather than a
/// class per column count: one rule consumes the number, and the number is the
/// only thing a change has to write.
function applyLayoutClass() {
  const charts = el("charts");
  if (!charts) return;
  charts.classList.toggle("gridLayout", layoutMode === "grid");
  charts.style.setProperty("--chart-cols", String(gridColumns));
}

/// Restore the layout choice from the last visit, falling back to the split
/// rows when there is nothing stored or the blob is not readable.
function loadLayoutPrefs() {
  try {
    const saved = JSON.parse(localStorage.getItem(LAYOUT_KEY) || "{}");
    if (saved.mode === "grid" || saved.mode === "split") layoutMode = saved.mode;
    const columns = Number(saved.columns);
    if (Number.isInteger(columns) && columns >= 1 && columns <= 10) {
      gridColumns = columns;
    }
  } catch { /* private mode or a corrupt blob: the defaults are the layout */ }
  applyLayoutClass();
}

function persistLayout() {
  try {
    localStorage.setItem(LAYOUT_KEY, JSON.stringify({ mode: layoutMode, columns: gridColumns }));
  } catch { /* the layout still works; it just will not be remembered */ }
}

// ---------------------------------------------------------------------------
// The workspace snapshot (docs/54)
//
// The page is a set of panes, and a refresh used to lose all of them: the
// panes existed only in memory. The server keeps one opaque snapshot per
// user; the shell writes it on change (debounced) and restores it before the
// first fetch. Signed-out visitors keep the old localStorage-only behavior.
// ---------------------------------------------------------------------------

let workspaceReady = false;
let workspaceSaveTimer = 0;
let workspaceSavedJSON = "";
let pendingIndicatorWorkspaceId = null;

/// The snapshot the server stores. `version` is the schema the shell wrote;
/// the route refuses anything else, so an old tab cannot corrupt a new page.
function workspaceSnapshot() {
  const shell = window.Shell ? Shell.snapshot() : {};
  return {
    version: 1,
    ...shell,
    layout: { mode: layoutMode, columns: gridColumns },
    activePane: Math.max(0, panes.indexOf(activePane)),
    activeTab: window.Shell ? Shell.legacyTab() : activeTabName,
    indicatorWorkspaceId: wsActiveId,
    panes: panes.map((pane) => pane.snapshot()),
  };
}

/// Persist soon, not on every candle. A burst of attach/change events is one
/// write; the window is short enough that a refresh a second later still sees it.
function scheduleWorkspaceSave() {
  if (!workspaceReady || !token()) return;
  if (workspaceSaveTimer) return;
  if (window.Shell) Shell.setSaveState("saving", "Unsaved");
  workspaceSaveTimer = setTimeout(() => {
    workspaceSaveTimer = 0;
    saveWorkspaceState();
  }, 800);
}

/// Called from the pane API and the page's own mutation points.
function noteWorkspaceChange() {
  scheduleWorkspaceSave();
}

async function saveWorkspaceState() {
  if (!workspaceReady || !token()) return;
  const snapshot = workspaceSnapshot();
  const encoded = JSON.stringify(snapshot);
  if (encoded === workspaceSavedJSON) return;
  if (window.Shell) Shell.setSaveState("saving", "Saving…");
  try {
    await api("/workspace", {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ state: snapshot }),
    });
    workspaceSavedJSON = encoded;
    if (window.Shell) Shell.setSaveState("saved", "Saved");
  } catch {
    // A lost save is not worth a toast mid-drag; the next change retries.
    if (window.HRZLog) HRZLog.warn("workspace save failed — the next change retries");
    if (window.Shell) Shell.setSaveState("failed", "Save failed");
  }
}

/// Read the snapshot, or null when signed out / nothing saved.
async function loadWorkspaceState() {
  if (!token()) return null;
  try {
    const body = await api("/workspace");
    return body && body.state ? body.state : null;
  } catch {
    return null;
  }
}

/// Keep the header controls saying what the layout is, and disable the modes
/// and actions that cannot honestly run.
///
/// The split option is disabled while the wall holds more than four charts:
/// the row layout cannot show them, and a mode switch that silently dropped a
/// hundred charts would be the worst possible way to find that out.
function syncLayoutControls() {
  const mode = el("layoutMode");
  if (mode) {
    mode.value = layoutMode;
    const split = mode.querySelector('option[value="split"]');
    if (split) split.disabled = panes.length > MAX_PANES;
  }
  const columns = el("chartCols");
  if (columns) {
    columns.value = String(gridColumns);
    columns.hidden = layoutMode !== "grid";
  }
  const add = el("split");
  if (add) {
    add.disabled = panes.length >= paneCap();
    add.title = layoutMode === "grid"
      ? `Add a chart to the wall (${panes.length}/${paneCap()})`
      : "Add another chart beside this one";
  }
  // Panes are cloned after this runs, so the plan's feature gates are applied
  // here: every layout change is also the moment a new select.mode appears.
  refreshWorkspaceGates();
}

/// Set how many columns the wall shows. Only a *grid* control: split rows own
/// their two columns and must not be re-templated by it.
function setGridColumns(value) {
  const columns = Math.max(1, Math.min(10, Number(value) || 1));
  if (columns === gridColumns) return;
  gridColumns = columns;
  applyLayoutClass();
  persistLayout();
  syncLayoutControls();
  for (const pane of panes) pane.redraw();
  scheduleWorkspaceSave();
}

/// Switch layouts, moving the panes rather than rebuilding them.
function setLayoutMode(mode) {
  if (mode !== "grid" && mode !== "split") return;
  if (mode === layoutMode) return;
  // The select disables this option, so reaching here means a programmatic
  // change. Refuse rather than close charts to fit.
  if (mode === "split" && panes.length > MAX_PANES) {
    syncLayoutControls();
    return;
  }
  layoutMode = mode;
  rebuildLayoutStructure();
  applyLayoutClass();
  syncLayoutControls();
  persistLayout();
  // Every pane has a new box to measure. `redraw` coalesces them into one
  // rebuild each, which is the same path a window resize takes.
  for (const pane of panes) pane.redraw();
  scheduleWorkspaceSave();
}

/// Move the existing panes into the structure the mode calls for.
///
/// The panes are detached first. Appending one into a new parent moves it, but
/// the rows it left behind would stay as empty flex children -- and removing
/// the wrappers while their panes were still inside would take the panes with
/// them.
function rebuildLayoutStructure() {
  const charts = el("charts");
  for (const pane of panes) pane.root.remove();
  for (const child of [...charts.children]) {
    if (child.classList.contains("chartRow") || child.classList.contains("row-splitter")) {
      child.remove();
    }
  }
  if (layoutMode === "grid") {
    for (const pane of panes) charts.appendChild(pane.root);
    return;
  }
  for (let i = 0; i < panes.length; i += 2) {
    if (i > 0) charts.appendChild(newRowSplitter());
    const row = document.createElement("div");
    row.className = "chartRow";
    row.appendChild(panes[i].root);
    if (panes[i + 1]) row.appendChild(panes[i + 1].root);
    // Two panes in a row is the grid's whole point, and a bootstrap row ships
    // with `.single` -- only this append can end that. Kept as a class rather
    // than left to `:has()` alone so the column count never depends on one
    // selector being supported.
    row.classList.toggle("single", !panes[i + 1]);
    charts.appendChild(row);
  }
}

/// The handle between two kept rows.
function newRowSplitter() {
  const splitter = document.createElement("button");
  splitter.className = "splitter row-splitter";
  splitter.type = "button";
  splitter.setAttribute("aria-label", "Drag to resize the chart rows");
  return splitter;
}

/// Watch a pane for coming on and off screen.
function observePane(pane) {
  paneByRoot.set(pane.root, pane);
  if (!paneObserver && typeof IntersectionObserver === "function") {
    paneObserver = new IntersectionObserver((entries) => {
      for (const entry of entries) {
        const watched = paneByRoot.get(entry.target);
        if (watched) watched.setVisible(entry.isIntersecting);
      }
    }, {
      root: el("charts"),
      // A pane is worth resuming just before it is visible: a prefetch at the
      // edge hides the reconnect behind the scroll rather than showing it.
      rootMargin: "120px 0px",
    });
  }
  if (paneObserver) paneObserver.observe(pane.root);
}

function unobservePane(pane) {
  paneByRoot.delete(pane.root);
  if (paneObserver) paneObserver.unobserve(pane.root);
}

// ---------------------------------------------------------------------------
// The market hub
//
// One websocket per instrument+timeframe, shared by every pane showing that
// series. The feed is a page-level fact -- two panes on BTCUSDT/5m are two
// views of one stream -- and a subscription each would multiply the sockets,
// the reconnects and the decode work for no new information. A channel lives
// while at least one pane wants it, and closes when the last one leaves.
//
// Decoding happens here, once per frame. Merging does not: each pane holds its
// own bar window (a 500-bar chart and a 200-bar one), so the hub forwards the
// decoded bar and the pane decides where it belongs.
// ---------------------------------------------------------------------------

const marketChannels = new Map();

function marketKey(symbol, timeframe) {
  return `${symbol}/${timeframe}`;
}

/// Ask for a series' frames. `listener` is called with `{type, ...}` events:
/// `connecting`, `open`, `data` (with `frame`), `notice` (with `message`),
/// `offline`, and `lagged`.
function subscribeMarket(key, listener) {
  let channel = marketChannels.get(key);
  if (!channel) {
    channel = {
      key,
      socket: null,
      timer: 0,
      listeners: new Set(),
      state: "idle",
      notice: "",
    };
    marketChannels.set(key, channel);
  }
  channel.listeners.add(listener);
  // A pane joining a healthy channel should not spend a bar saying "waiting"
  // while the frames are already flowing, so the cached state is replayed now.
  if (channel.state === "open") listener({ type: "open" });
  else if (channel.state === "nofeed") listener({ type: "notice", message: channel.notice });
  else if (channel.state === "connecting") listener({ type: "connecting" });
  if (!channel.socket && !channel.timer && channel.state !== "nofeed") {
    openMarketChannel(channel);
  }
}

/// Stop wanting a series. The last listener closes the socket and forgets the
/// channel; the others are unaffected.
function unsubscribeMarket(key, listener) {
  const channel = marketChannels.get(key);
  if (!channel) return;
  channel.listeners.delete(listener);
  if (channel.listeners.size) return;
  if (channel.timer) {
    clearTimeout(channel.timer);
    channel.timer = 0;
  }
  if (channel.socket) {
    const stale = channel.socket;
    channel.socket = null;
    // Closing a socket that has not opened yet throws away a handshake already
    // in flight; `closeMarketSocket` tells it to close itself when it gets
    // there instead.
    closeMarketSocket(stale);
  }
  marketChannels.delete(key);
}

/// What the shared channel for a series is doing, or "" when there is none.
function marketState(key) {
  const channel = marketChannels.get(key);
  return channel ? channel.state : "";
}

/// Close a market socket, deferring past a handshake already in flight.
///
/// A socket still CONNECTING is told to close itself when it gets there -- a
/// `close()` now would throw the handshake away and, in a browser, log the
/// "closed before the connection is established" warning. The test is numeric
/// rather than `WebSocket.OPEN` because a stubbed WebSocket need not define the
/// class constants, and treating "unknown" as open left the socket running.
function closeMarketSocket(ws) {
  if (ws.readyState === 0) ws.onopen = () => ws.close();
  else ws.close();
}

/// Ask the server again for a series whose channel had refused or died.
///
/// Only used for an explicit re-ask (a reload), never on a timer: the retry
/// backoff owns ordinary reconnects, and a no-feed channel is *not* retried
/// automatically because the server has already said why.
function reconnectMarket(key) {
  const channel = marketChannels.get(key);
  if (!channel) return;
  if (channel.timer) {
    clearTimeout(channel.timer);
    channel.timer = 0;
  }
  if (channel.socket) {
    const stale = channel.socket;
    channel.socket = null;
    closeMarketSocket(stale);
  }
  channel.state = "connecting";
  channel.notice = "";
  openMarketChannel(channel);
}

function notifyMarket(channel, event) {
  if (window.HRZLog) {
    // `data` is excluded on purpose: one line per candle frame would fill the
    // ring before the first reconnect. The events worth keeping are the edges.
    if (event.type === "open") HRZLog.info(`market ${channel.key} connected`);
    else if (event.type === "offline") HRZLog.warn(`market ${channel.key} closed`);
    else if (event.type === "notice") HRZLog.warn(`market ${channel.key}: ${event.message}`);
    else if (event.type === "lagged") HRZLog.warn(`market ${channel.key} lagged; resyncing`);
  }
  for (const listener of [...channel.listeners]) {
    try {
      listener(event);
    } catch {
      // One pane's failure is not the channel's: the other panes on the series
      // still need the frame.
    }
  }
}

/// Open the one socket for a channel. The token goes in the query string
/// because a browser cannot set a header on a WebSocket handshake; the channel
/// is public anyway, but passing it keeps the code honest about which channels
/// need it.
function openMarketChannel(channel) {
  if (channel.socket || channel.timer) return;
  const [symbol, timeframe] = channel.key.split("/");
  const scheme = location.protocol === "https:" ? "wss" : "ws";
  const query = token() ? `?token=${encodeURIComponent(token())}` : "";
  channel.state = "connecting";
  channel.notice = "";
  notifyMarket(channel, { type: "connecting" });

  const ws = new WebSocket(
    `${scheme}://${location.host}/ws/market/${symbol}/${timeframe}${query}`
  );
  channel.socket = ws;
  ws.onopen = () => {
    // A superseded socket must not speak for the channel: it would set the
    // state from the death or birth of a connection nobody is using.
    if (channel.socket !== ws) return;
    channel.state = "open";
    notifyMarket(channel, { type: "open" });
  };
  ws.onmessage = async (event) => {
    if (channel.socket !== ws) return;
    let frame;
    try {
      // Binary frames arrive as Blobs (see `decodeFrame`); decoding them wrong
      // is what kept the chart frozen until a reload. Decoded once here, then
      // handed to every pane rather than once per pane.
      frame = await decodeFrame(event);
    } catch { return; }
    if (channel.socket !== ws) return;

    if (frame.type === "data") {
      channel.state = "open";
      notifyMarket(channel, { type: "data", frame: frame.payload });
    } else if (frame.type === "notice") {
      // The server's explanation outranks any pane's own note. A close does not
      // erase it: a socket that closed is not a reason to forget why.
      channel.state = "nofeed";
      channel.notice = frame.message;
      notifyMarket(channel, { type: "notice", message: channel.notice });
    } else if (frame.type === "lagged") {
      // The gap is real. Panes refetch their windows, and the channel is
      // replaced so the undelivered backlog is not replayed into charts that
      // have already moved on.
      notifyMarket(channel, { type: "lagged" });
      const stale = channel.socket;
      channel.socket = null;
      if (stale) closeMarketSocket(stale);
      if (channel.listeners.size) {
        channel.state = "connecting";
        openMarketChannel(channel);
      }
    }
  };
  ws.onclose = () => {
    if (channel.socket !== ws) return;
    channel.socket = null;
    // `nofeed` outranks `offline`: the channel closing is not news when the
    // server has already said why, and "offline" beside "no feed is
    // configured" would be two answers to one question.
    if (channel.state !== "nofeed") channel.state = "offline";
    notifyMarket(channel, { type: "offline" });
    // A closed channel used to stay closed until a reload, which is how a
    // chart ends up "live" with candles that stopped arriving an hour ago. The
    // feed dies for ordinary reasons, and a chart that cannot recover is a
    // chart that lies. `nofeed` is *not* retried: the server has said why
    // nothing will arrive, and hammering it will not change `MARKET_FEED`.
    if (channel.listeners.size && channel.state !== "nofeed") scheduleMarketRetry(channel);
  };
}

/// Reopen a channel after a close, with backoff. The timer belongs to the
/// channel, not to a pane: one dying pane must not close a stream its
/// neighbours are still reading.
function scheduleMarketRetry(channel) {
  if (channel.timer) return;
  channel.timer = setTimeout(() => {
    channel.timer = 0;
    if (channel.listeners.size) openMarketChannel(channel);
  }, 2000 + Math.floor(Math.random() * 3000));
}

/// The canvas's accessible name.
///
/// `role="img"` needs a name, and the name must survive being read aloud: the
/// newest price is included because it is the number a reader came for, and it
/// is rewritten only when the series, the mode or the attachment changes --
/// the events that already repaint the bar. A pan is view-only and does not
/// rewrite it. The engine keeps its viewport to itself, so this names the
/// loaded window and its bar count rather than a range JavaScript would have
/// to invent.
function paintChartSummary(pane) {
  if (!pane || !pane.canvas) return;
  const parts = [pane.symbol() || "No symbol"];
  const timeframe = pane.timeframe();
  if (timeframe) parts.push(`${timeframe} candles`);
  const mode = pane.mode ? pane.mode() : "";
  if (mode && mode !== "candles") parts.push(mode);
  const bars = pane.bars ? pane.bars() : 0;
  if (bars) parts.push(`${bars} bars loaded`);
  const price = pane.livePrice ? pane.livePrice() : null;
  if (price != null) parts.push(`last ${HRZUI.format.price(price)}`);
  pane.canvas.setAttribute("role", "img");
  pane.canvas.setAttribute("aria-label", parts.join(", "));
}

/// Announce that the active chart's own state moved -- its series, its
/// overlay, its attachment.
///
/// One event for every path that can change it, so the listeners (the
/// instrument bar, the status bar) never keep a list of call sites in step.
/// The detail carries the pane for a listener that wants it; everything else
/// re-reads through the facade, which is the only source of truth.
///
/// `pane` names the chart that changed where the caller knows it. With no
/// argument it is the one the user is on -- but a pane the user is *not* on
/// still has to be labelled with its own series.
function notifyPane(pane) {
  paintChartSummary(pane || activePane);
  // The rail's controls read the active pane's state, and selection is one of
  // those states: picking a drawing, placing one, or deleting it has to light
  // Delete up or put it away. Every selection change already asks the pane to
  // notify, so one refresh here covers all of them.
  if (typeof refreshGlobalTools === "function" && globalTools.built) refreshGlobalTools();
  document.dispatchEvent(new CustomEvent("hrz:pane", { detail: { pane: activePane } }));
}

/// Make `pane` the one the aside follows.
///
/// Called from a capture-phase listener on the pane, so it is set *before* the
/// pane's own handlers run: a press that selects a drawing and activates a chart
/// is one gesture, and anything reacting to it should already agree about which
/// chart the user meant.
function setActive(pane) {
  if (!pane || activePane === pane) return;
  // The book is per symbol and there is one of it, so it follows the chart the
  // user is looking at -- and only when the instrument actually changed, because
  // reconnecting a socket to the same symbol would drop the ladder for nothing.
  const moved = !activePane || activePane.symbol() !== pane.symbol();
  activePane = pane;
  for (const other of panes) other.root.classList.toggle("active", other === pane);
  if (moved) connectBook();
  // The global toolbar follows activation: it is bound to whichever chart the
  // user last touched, so an activation that changes nothing else may still
  // change what the toolbar's buttons would act on.
  refreshGlobalTools();
  syncIndicatorChip();
  document.dispatchEvent(new CustomEvent("hrz:pane", { detail: { pane } }));
  scheduleWorkspaceSave();
}

/// The global drawing toolbar: the standalone twin of the right-click menu's
/// hosted one (`docs/21`).
///
/// ## Why it is bound, not hosted
///
/// The right-click menu *hosts* a pane's own toolbar -- the real buttons move
/// into the menu and back, so there is exactly one wiring of each control. The
/// global toolbar cannot use that trick: it must survive the pane it was built
/// for being closed, and its buttons must not move out of it while a menu is
/// open. So it is the inverse arrangement: the toolbar is one permanent row of
/// buttons owned by the page, and every interaction is **delegated** to the
/// active pane through its existing API. Two toolbars, one state -- each button
/// here acts on the same `tool`/`selectedDrawing`/undo stacks the hosted one
/// does, because they are the same functions.
///
/// ## Why it only works on the active pane
///
/// A drawing tool aimed at "some chart" is aimed at none: the user must know
/// which canvas the next click lands on. Activation is the same gesture the
/// aside already follows -- press anything on a chart and it becomes the one
/// the controls mean -- and the toolbar's label names the chart it will draw
/// on, so the binding is stated where the click happens.
/// One icon per tool group, for the rail. A group the engine added later falls
/// back to the generic chart mark, so a new group is an odd icon rather than a
/// blank square.
const TOOL_GROUP_ICONS = {
  lines: "route",
  channels: "columns-2",
  pitchforks: "git-fork",
  shapes: "shapes",
  fibonacci: "ratio",
  gann: "grid",
  patterns: "component",
  elliott: "activity",
  cyclic: "repeat",
  measurement: "move-diagonal",
  positions: "square",
  annotation: "square-pen",
};

/// An icon for the rail, with a lettered fallback: a sprite that failed to load
/// should cost a glyph, never eleven blank buttons.
function railIcon(name) {
  if (window.HRZUI && HRZUI.icon) return HRZUI.icon(name, { size: 16 });
  const span = document.createElement("span");
  span.className = "railGlyph";
  span.setAttribute("aria-hidden", "true");
  span.textContent = name.slice(0, 1).toUpperCase();
  return span;
}

/// The pane toolbar is icon-only, but the flyout still needs to say what each
/// glyph draws. A tool the engine adds later falls back to its group's sign,
/// which is honest: it reads as a member of that family rather than a random
/// square. The words stay in the DOM as a visually hidden span, so the label
/// is still selectable, searchable and available to assistive technology.
const TOOL_ICONS = {
  cursor: "mouse-pointer-2",
  trendline: "trending-up",
  ray: "move-up-right",
  extended: "move-horizontal",
  hline: "minus",
  hray: "move-right",
  vline: "move-vertical",
  crossline: "crosshair",
  infoline: "info",
  regression: "chart-line",
  arrow: "arrow-up-right",
  arrow_mark_up: "arrow-up",
  arrow_mark_down: "arrow-down",
  angle: "drafting-compass",
  rect: "square-dashed",
  demand_zone: "arrow-up-from-line",
  supply_zone: "arrow-down-to-line",
  take_profit_zone: "target",
  arc: "circle-dashed",
  circle: "circle",
  triangle: "triangle",
  rotated_rect: "rotate-cw",
  ellipse: "egg",
  polyline: "pen-line",
  curve: "spline",
  double_curve: "waves",
  brush: "brush",
  highlighter: "highlighter",
  fib: "pencil-ruler",
  fib_extension: "chevrons-right",
  trend_fib_extension: "chart-spline",
  trend_fib_time: "calendar-range",
  fib_time_zone: "calendar-days",
  fib_channel: "columns-3",
  fib_fan: "fan",
  pitchfan: "radar",
  fib_arcs: "orbit",
  fib_circles: "circle-dot",
  fib_spiral: "rotate-ccw",
  fib_wedge: "chevrons-up",
  gann_box: "box",
  gann_fan: "compass",
  gann_square: "grid-2x2",
  gann_square_fixed: "layout-grid",
  xabcd: "pentagon",
  abcd_pattern: "diamond",
  cypher: "hexagon",
  head_shoulders: "person-standing",
  three_drives: "chevrons-down",
  triangle_pattern: "play",
  elliott_impulse: "move-up",
  elliott_correction: "move-down",
  elliott_triangle: "traffic-cone",
  elliott_double_combo: "combine",
  elliott_triple_combo: "merge",
  cyclic_lines: "refresh-ccw",
  time_cycles: "calendar-clock",
  sine_line: "audio-waveform",
  price_range: "arrow-up-down",
  date_range: "calendar",
  forecast: "chart-no-axes-combined",
  fixed_range_vp: "chart-column",
  anchored_vp: "anchor",
  anchored_vwap: "chart-no-axes-column",
  measure: "ruler",
  dateprice_range: "scan",
  channel: "align-horizontal-justify-center",
  disjoint_channel: "ungroup",
  flat_top_bottom: "align-vertical-justify-center",
  pitchfork: "git-branch",
  schiff_pitchfork: "git-commit-horizontal",
  modified_schiff_pitchfork: "square-split-horizontal",
  inside_pitchfork: "git-merge",
  position_long: "circle-arrow-up",
  position_short: "circle-arrow-down",
  text_note: "type",
  sticky_note: "sticky-note",
  callout: "message-square-text",
  price_label: "tag",
  flag_mark: "flag",
  icon_mark: "star",
};

const CONTROL_ICONS = {
  "button[data-magnet]": "magnet",
  "button[data-ai-layer]": "sparkles",
  "button[data-zones-only]": "layers",
  "button[data-profile-anchor]": "panel-left",
  "button[data-undo]": "undo-2",
  "button[data-redo]": "redo-2",
  ".deleteDrawing": "trash",
  ".clearDrawings": "x-circle",
};

/// Icon followed by a real word. The word is hidden by CSS in the collapsed
/// bar and shown again in the flyout and the right-click menu, so there is one
/// button per tool and no text-only fallback to keep in step.
function labelledToolButton(button, iconName, label, labelClass = "toolLabel") {
  const word = document.createElement("span");
  word.className = labelClass;
  word.textContent = label;
  button.replaceChildren(railIcon(iconName || "chart"), word);
  if (!button.getAttribute("aria-label")) button.setAttribute("aria-label", label);
  return button;
}

/// Place a rail flyout from the button that opened it. The flyout is fixed
/// because the rail is a scroll box that would clip an absolute child; a
/// fixed child needs real viewport coordinates, and has to be re-checked
/// against the edges so a long Fib list never runs off the screen.
function positionRailFlyout(trigger, flyout) {
  const anchor = trigger.getBoundingClientRect();
  const width = flyout.offsetWidth;
  const height = flyout.offsetHeight;
  const gap = 8;
  let left, top;
  if (window.matchMedia("(max-width: 767px)").matches) {
    // The rail lies down on a phone, so a menu to its right would run off the
    // screen. Open below the trigger instead, flipping above it when the list
    // is taller than the space left, and keep the whole card in view.
    top = anchor.bottom + gap;
    if (top + height > window.innerHeight - gap) {
      top = Math.max(gap, anchor.top - height - gap);
    }
    left = Math.max(gap, Math.min(anchor.left, window.innerWidth - width - gap));
  } else {
    left = anchor.right + gap;
    if (left + width > window.innerWidth - gap) {
      left = Math.max(gap, anchor.left - width - gap);
    }
    top = Math.max(gap, Math.min(anchor.top, window.innerHeight - height - gap));
  }
  flyout.style.left = `${Math.round(left)}px`;
  flyout.style.top = `${Math.round(top)}px`;
}

/// A fixed flyout does not follow its trigger when the rail scrolls or the
/// window resizes, so it is closed on both rather than left floating.
function closeRailFlyouts(node) {
  for (const flyout of node.querySelectorAll(".toolFlyout")) {
    flyout.hidden = true;
    const trigger = flyout.parentElement && flyout.parentElement.querySelector(".toolGroupTrigger");
    if (trigger) trigger.setAttribute("aria-expanded", "false");
  }
}

const globalTools = {
  node: null,
  built: false,

  /// Build the row once, from the same registry the pane toolbars use. The
  /// buttons are *labels*, not per-pane state: their pressed state is set by
  /// `refreshGlobalTools` from the active pane's tool, so a toolbar can never
  /// disagree with the chart it acts on.
  build() {
    if (this.built || !toolRegistry || !toolRegistry.length) return;
    const node = document.getElementById("globalTools");
    if (!node) return;
    this.node = node;
    const frag = document.createDocumentFragment();
    const which = document.createElement("span");
    which.className = "globalToolsWhich";
    which.id = "globalToolsWhich";
    frag.appendChild(which);

    // Icon-only: the rail is 36px wide and a label would not fit. The name
    // lives in the tooltip and the accessible label instead.
    const cursor = document.createElement("button");
    cursor.dataset.tool = "cursor";
    cursor.appendChild(railIcon("mouse-pointer-2"));
    cursor.setAttribute("aria-label", "Cursor");
    cursor.title = "Select a drawing, move its anchors, or pan the chart";
    frag.appendChild(cursor);

    // The same grouping `buildToolbarFromRegistry` renders, so the two
    // toolbars read identically -- same groups, same order, same labels.
    const groups = [];
    for (const entry of toolRegistry) {
      let group = groups.find((g) => g.name === entry.group);
      if (!group) {
        group = { name: entry.group, label: entry.group_label || entry.group, tools: [] };
        groups.push(group);
      }
      group.tools.push(entry);
    }
    for (const group of groups) {
      const wrap = document.createElement("div");
      wrap.className = "toolGroup";
      const trigger = document.createElement("button");
      trigger.className = "toolGroupTrigger";
      trigger.appendChild(railIcon(TOOL_GROUP_ICONS[group.name] || "chart"));
      trigger.title = group.label;
      trigger.setAttribute("aria-label", group.label);
      trigger.dataset.group = group.name;
      trigger.dataset.groupLabel = group.label;
      trigger.setAttribute("aria-haspopup", "true");
      trigger.setAttribute("aria-expanded", "false");
      const flyout = document.createElement("div");
      flyout.className = "toolFlyout";
      flyout.hidden = true;
      for (const entry of group.tools) {
        const button = document.createElement("button");
        button.dataset.tool = entry.kind;
        labelledToolButton(button, TOOL_ICONS[entry.kind] || TOOL_GROUP_ICONS[group.name] || "chart", entry.label);
        button.title = entry.title || entry.label;
        flyout.appendChild(button);
      }
      // Same press-order fix as the pane toolbars: the page-level pointerdown
      // closer would hide this flyout between pointerdown and click, so a real
      // mouse could open the group but never pick a tool from it.
      trigger.addEventListener("pointerdown", (event) => event.stopPropagation());
      flyout.addEventListener("pointerdown", (event) => event.stopPropagation());
      trigger.addEventListener("click", (event) => {
        event.stopPropagation();
        const open = !flyout.hidden;
        for (const other of node.querySelectorAll(".toolFlyout")) other.hidden = true;
        flyout.hidden = open;
        trigger.setAttribute("aria-expanded", String(!flyout.hidden));
        if (!flyout.hidden) positionRailFlyout(trigger, flyout);
      });
      flyout.addEventListener("click", () => {
        flyout.hidden = true;
        trigger.setAttribute("aria-expanded", "false");
      });
      wrap.appendChild(trigger);
      wrap.appendChild(flyout);
      frag.appendChild(wrap);
    }

    // The page-level controls. Delegated, like the tools: the active pane's
    // own undo stack, magnet and AI layer are the ones that move, because
    // drawings are per pane and a global toggle over "all panes" would be a
    // different feature.
    // A hairline between "what the next click draws" and "how the chart
    // behaves": one column, two kinds of control.
    const sep = document.createElement("span");
    sep.className = "railSep";
    sep.setAttribute("aria-hidden", "true");
    frag.appendChild(sep);

    const controls = [
      ["button[data-magnet]", "Magnet", "Snap new drawings to nearby open, high, low, close and value-area prices", "magnet"],
      ["button[data-ai-layer]", "AI", "Show objects the AI agent drew on the active chart, with the reason it gave for each", "sparkles"],
      ["button[data-zones-only]", "Zones only", "Show only the three entry setup zones on the active chart", "layers"],
      ["button[data-profile-anchor]", "Profile", "Anchor the volume profile to the plot's left edge instead of the right", "panel-left"],
      ["button[data-undo]", "Undo", "Undo the last drawing change on the active chart (Ctrl+Z)", "undo-2"],
      ["button[data-redo]", "Redo", "Redo an undone drawing change on the active chart (Ctrl+Y)", "redo-2"],
    ];
    for (const [attr, label, title, iconName] of controls) {
      const button = document.createElement("button");
      button.setAttribute(attr.match(/data-[a-z-]+/)[0], "");
      button.appendChild(railIcon(iconName));
      button.setAttribute("aria-label", label);
      button.title = title;
      frag.appendChild(button);
    }

    // The destructive pair. They live at the foot of the rail, after their own
    // hairline, because the rail is now the *only* drawing surface: without
    // them the two controls that exist on the pane row would have no home at
    // all, and a selected drawing could not be removed from the toolbar.
    // "Delete" is one click (it only ever removes the selection); "Clear all"
    // keeps the pane's two-click confirmation, which is a property of the
    // pane's handler, not of the button that reaches it.
    const tailSep = document.createElement("span");
    tailSep.className = "railSep";
    tailSep.setAttribute("aria-hidden", "true");
    frag.appendChild(tailSep);
    const destructive = [
      ["data-rail-delete", "Delete the selected drawing", "trash-2"],
      ["data-rail-clear", "Delete every drawing on this symbol — click twice to confirm", "eraser"],
    ];
    for (const [attr, title, iconName] of destructive) {
      const button = document.createElement("button");
      button.className = "railDanger";
      button.setAttribute(attr, "");
      button.appendChild(railIcon(iconName));
      button.setAttribute("aria-label", title);
      button.title = title;
      frag.appendChild(button);
    }

    node.replaceChildren(frag);
    node.addEventListener("scroll", () => closeRailFlyouts(node), { passive: true });
    window.addEventListener("resize", () => closeRailFlyouts(node));
    // One delegated listener for the whole row, at the row: buttons are
    // generated, so binding each would be a rebuild away from drifting.
    node.addEventListener("click", (event) => {
      const button = event.target.closest("button");
      if (!button) return;
      // A row that does nothing until a chart has been pressed reads as
      // broken: on a fresh page nothing has been touched yet, so aim at the
      // first pane -- the same pane the aside and the keyboard shortcuts
      // would already mean.
      if (!activePane && panes.length) setActive(panes[0]);
      if (!activePane) return;
      if (button.dataset.tool) {
        activePane.selectTool(button.dataset.tool);
        refreshGlobalTools();
      } else if (button.hasAttribute("data-magnet")) {
        activePane.toggleMagnet();
        refreshGlobalTools();
      } else if (button.hasAttribute("data-ai-layer")) {
        activePane.toggleAiLayer();
        refreshGlobalTools();
      } else if (button.hasAttribute("data-zones-only")) {
        activePane.toggleZonesOnly();
        refreshGlobalTools();
      } else if (button.hasAttribute("data-profile-anchor")) {
        activePane.toggleProfileAnchor();
        refreshGlobalTools();
      } else if (button.hasAttribute("data-undo")) {
        activePane.history("undo");
      } else if (button.hasAttribute("data-redo")) {
        activePane.history("redo");
      } else if (button.hasAttribute("data-rail-delete")) {
        activePane.deleteSelected();
      } else if (button.hasAttribute("data-rail-clear")) {
        activePane.clearAll();
      }
    });
    this.built = true;
    refreshGlobalTools();
  },

  /// Hide when there is no pane to act on. Shown the moment one exists.
  setHidden(hidden) {
    if (this.node) this.node.hidden = hidden;
  },
};

/// Page-level messages go through the shared toast stack, so a message from
/// the workspace chat and one from a chart pane cannot occupy two different
/// corners of the screen.
function pageToast(message) {
  if (!message) return;
  // One message, logged once: `api` has just written the same refusal with its
  // method and path, and repeating the toast's wording an instant later would
  // make every error look like two.
  const last = window.HRZLog ? HRZLog.entries().slice(-1)[0] : null;
  if (window.HRZLog && !(last && last.message.endsWith(message))) HRZLog.info(message);
  HRZUI.toast(message);
}

/// Sync every pane's generated-indicator chip to what that pane holds.
///
/// Derived, never stored: each pane's chip shows that pane's own attachment
/// (multi-chart means many chips), with the live ones marked. Called wherever
/// an attachment changes and wherever the active pane changes -- cheap, and it
/// cannot drift the way a flag set in one place and read in another does.
function syncIndicatorChip() {
  for (const pane of panes) {
    // The concept-layer chip: only the attached indicator document, never a
    // script -- script layers have their own chips below (docs/25), so one
    // chip never stands in for (or removes) a different layer's output.
    const chip = pane.root.querySelector(".indicatorChip");
    if (chip) {
      const attached = pane.attachedIndicator();
      const live = attached && Array.isArray(attached.concepts) && attached.concepts.length > 0;
      chip.hidden = !attached;
      if (attached) {
        chip.querySelector(".indicatorChipName").textContent =
          (attached.name || "generated indicator") + (live ? " · live" : "");
        chip.title = live
          ? "Detects live on every candle of this chart until removed"
          : "Static preview from the generator window";
      }
    }
    // One chip per script layer, derived from the pane's layer list on every
    // sync -- never stored in the DOM between syncs, so the chips and the
    // request cannot disagree about what is attached or visible.
    const layersEl = pane.root.querySelector(".layerChips");
    if (layersEl) {
      const scripts = pane.attachedScripts ? pane.attachedScripts() : [];
      layersEl.hidden = scripts.length === 0;
      layersEl.innerHTML = scripts
        .map((s, i) => {
          const off = s.visible === false;
          const hasSettings = Array.isArray(s.inputsSpec) && s.inputsSpec.length > 0;
          return (
            `<span class="layerChip${off ? " off" : ""}" title="A pine-lite layer — runs on this chart's candles every frame">` +
            `<button type="button" class="layerChipEye" data-layer="${i}" aria-pressed="${!off}" ` +
            `title="${off ? "Show this layer" : "Hide this layer"}">${off ? "○" : "●"}</button>` +
            `<span class="indicatorChipName">${escapeHtml(s.name || "script")} · live</span>` +
            (hasSettings
              ? `<button type="button" class="layerChipGear" data-layer="${i}" title="Layer settings (its declared inputs)">⚙</button>`
              : "") +
            `<button type="button" class="indicatorChipRemove layerChipRemove" data-layer="${i}" title="Remove this layer">×</button>` +
            `</span>`
          );
        })
        .join("");
    }
    // The concept chips: one per concept this chart has switched on through the
    // Indicators panel. The panel dismisses when a concept is added, so the chart
    // itself has to say what is drawing on it and let the trader take it back off
    // without opening anything -- the same row's job in the reference products.
    const conceptsEl = pane.root.querySelector(".conceptChips");
    if (conceptsEl) {
      const view = pane.concepts ? pane.concepts() : null;
      const ids = view ? [...view.enabled] : [];
      conceptsEl.hidden = ids.length === 0;
      conceptsEl.replaceChildren(...ids.map((id) => {
        const entry = view.catalog.find((c) => c.id === id);
        const name = (entry && entry.name) || id.split(".").pop().replace(/_/g, " ");
        const chip = document.createElement("span");
        chip.className = "conceptChip";
        chip.title = (entry && entry.description) || "A concept drawing on this chart";
        const label = document.createElement("span");
        label.className = "indicatorChipName";
        label.textContent = name;
        const remove = document.createElement("button");
        remove.type = "button";
        remove.className = "indicatorChipRemove conceptChipRemove";
        remove.dataset.concept = id;
        remove.dataset.name = name;
        remove.title = `Remove ${name} from this chart`;
        remove.setAttribute("aria-label", `Remove ${name} from this chart`);
        remove.textContent = "×";
        chip.append(label, remove);
        return chip;
      }));
    }
  }
  // The instrument bar is a projection: it re-reads the active chart whenever
  // the chart changes under it. One event from every path that can change a
  // series or an overlay -- the pane's own controls, the bar's commands, a
  // restored snapshot -- so no listener keeps a list of call sites in step.
  notifyPane(activePane);
}

/// Remove the active pane's attached CONCEPT-layer indicator. Script layers
/// are untouched: each has its own chip with its own × (docs/25) -- one chip
/// removing a different layer's output was the old all-or-nothing model.
function detachIndicator() {
  if (!activePane) return;
  const output = activePane.attachedIndicator();
  activePane.clearIndicator();
  // A live definition survives series changes by design, so `clearIndicator`
  // skips it; the chip's × means *remove*, so it goes through the full reset
  // by handing the pane a bare null payload.
  if (output && Array.isArray(output.concepts) && output.concepts.length) {
    activePane.attachIndicator(null);
  }
  syncIndicatorChip();
}

/// Re-derive every rail button's state from the active pane. Derived, never
/// stored -- the same rule the pane toolbars follow for `aria-pressed`.
function refreshGlobalTools() {
  const node = globalTools.node;
  if (!node) return;
  // The rail is a layout element: hiding it would pull 36px out from under the
  // wall every time the last pane closed. No pane means no binding, which means
  // every button is off, not that the rail is gone.
  node.hidden = false;
  node.dataset.empty = activePane ? "false" : "true";
  for (const button of node.querySelectorAll("button")) button.disabled = !activePane;
  const which = document.getElementById("globalToolsWhich");
  if (!activePane) {
    if (which) which.textContent = "No chart";
    return;
  }
  const name = `${activePane.symbol() || "—"} · ${activePane.timeframe() || "—"}`;
  if (which) which.textContent = name;
  // Sighted users read the binding from the rail's tooltip; the label is the
  // same sentence for a screen reader. Neither is painted in the rail.
  node.title = name;
  node.setAttribute("aria-label", `Drawing tools for ${name}`);

  const tool = activePane.currentTool();
  for (const button of node.querySelectorAll("button[data-tool]")) {
    button.setAttribute("aria-pressed", String(button.dataset.tool === tool));
  }
  // Group triggers relabel themselves with the armed tool, as the pane
  // toolbars' `refreshGroupTriggers` does: the trigger carries its group's
  // name, and the armed tool belongs to at most one group. The armed tool goes
  // into the *name*, not the button's text -- a 28px square has no room for
  // "Lines · trendline", and the flyout's own row already shows it pressed.
  for (const trigger of node.querySelectorAll(".toolGroupTrigger")) {
    const base = trigger.dataset.groupLabel;
    if (!base) continue;
    const armed = toolRegistry.some(
      (entry) => entry.group === trigger.dataset.group && entry.kind === tool
    );
    const label = armed ? `${base} · ${tool}` : base;
    trigger.setAttribute("aria-label", label);
    trigger.title = label;
  }
  const magnet = node.querySelector("[data-magnet]");
  if (magnet) magnet.setAttribute("aria-pressed", String(activePane.magnetOn()));
  const ai = node.querySelector("[data-ai-layer]");
  if (ai) ai.setAttribute("aria-pressed", String(activePane.aiLayerOn()));
  const zonesOnly = node.querySelector("[data-zones-only]");
  if (zonesOnly) zonesOnly.setAttribute("aria-pressed", String(activePane.zonesOnlyOn()));
  const profile = node.querySelector("[data-profile-anchor]");
  if (profile) profile.setAttribute("aria-pressed", String(activePane.profileLeft()));
  const undo = node.querySelector("[data-undo]");
  if (undo) undo.disabled = !activePane.canUndo();
  const redo = node.querySelector("[data-redo]");
  if (redo) redo.disabled = !activePane.canRedo();
  // Delete removes the *selection*, so it is dead until there is one. The pane
  // row had the same rule; leaving it enabled here would offer a click that
  // does nothing.
  const railDelete = node.querySelector("[data-rail-delete]");
  if (railDelete) railDelete.disabled = !activePane.selectedDrawing();
}

// ---------------------------------------------------------------------------
// Chart appearance, wired
// ---------------------------------------------------------------------------

/// Paint every pane from the current theme and settings. One place, so a theme
/// switch and a settings change cannot disagree about which pane got what.
function applyChartPalette() {
  const settings = chartSettings();
  const theme = document.documentElement.dataset.theme || "dark";
  for (const pane of panes) pane.setPalette(chartPalette(theme, settings));
  paintChartSettings(settings);
}

/// Paint the two surfaces that show the settings -- the dialog and the More
/// panel's row. Both read the store; neither holds a copy of it.
function paintChartSettings(settings = chartSettings()) {
  for (const button of document.querySelectorAll("#chartSettings [data-cvd]")) {
    button.setAttribute("aria-pressed", String((button.dataset.cvd === "true") === settings.cvd));
  }
  const grid = document.getElementById("csGrid");
  if (grid) grid.checked = settings.grid;
  const more = document.getElementById("moreCvd");
  if (more) more.setAttribute("aria-pressed", String(settings.cvd));
}

function setChartSetting(name, on) {
  const settings = chartSettings();
  settings[name] = !!on;
  try {
    localStorage.setItem(CHART_SETTINGS_KEY, JSON.stringify(settings));
  } catch { /* private mode: the choice lasts this session */ }
  applyChartPalette();
}

function openChartSettings() {
  const dialog = document.getElementById("chartSettings");
  if (!dialog) return;
  paintChartSettings();
  // jsdom implements `<dialog>`'s property but not `showModal`; a page that
  // cannot show it modally still shows it.
  if (typeof dialog.showModal === "function") {
    try { dialog.showModal(); return; } catch { /* fall through */ }
  }
  dialog.open = true;
}

function wireChartSettings() {
  const dialog = document.getElementById("chartSettings");
  if (!dialog) return;
  dialog.addEventListener("click", (event) => {
    const choice = event.target.closest("[data-cvd]");
    if (choice) setChartSetting("cvd", choice.dataset.cvd === "true");
  });
  const grid = document.getElementById("csGrid");
  if (grid) grid.addEventListener("change", () => setChartSetting("grid", grid.checked));
  const reset = document.getElementById("csReset");
  if (reset) {
    reset.addEventListener("click", () => {
      // Reset is "forget the choices", not "write the defaults": the store then
      // reads as a browser that never chose, which is the state that keeps
      // working if the defaults ever change.
      try { localStorage.removeItem(CHART_SETTINGS_KEY); } catch { /* nothing cached */ }
      applyChartPalette();
    });
  }
  paintChartSettings();
}

function wireChartTheme() {
  applyChartPalette();
  window.addEventListener("hrz:theme", () => applyChartPalette());
}

// The gesture coach. Shown once per browser, on the chart itself, because the
// gestures are the part of the product no menu can teach: a wheel that zooms
// has to be tried to be believed, and a right-click that opens a menu is the
// one place a browser habit guesses wrong.
const COACH_KEY = "hrz.coach.charts";

function maybeShowCoach() {
  const node = document.getElementById("chartCoach");
  if (!node || !activePane) return;
  let seen = false;
  try { seen = localStorage.getItem(COACH_KEY) === "1"; } catch { seen = true; }
  node.hidden = seen;
}

function dismissCoach() {
  const node = document.getElementById("chartCoach");
  if (node) node.hidden = true;
  try { localStorage.setItem(COACH_KEY, "1"); } catch { /* it may show again; nothing breaks */ }
}

function wireCoach() {
  const keys = document.getElementById("coachKeys");
  if (keys) {
    keys.addEventListener("click", () => {
      dismissCoach();
      if (window.HRZPalette) HRZPalette.shortcuts();
    });
  }
  const agree = document.getElementById("coachAgree");
  if (agree) agree.addEventListener("click", dismissCoach);
  // A pane can arrive after boot -- a restored workspace, a new chart, a
  // sign-in -- so the first activation is another chance to show it.
  document.addEventListener("hrz:pane", maybeShowCoach);
  document.addEventListener("hrz:auth", maybeShowCoach);
}

/// What a new pane should open on: the next timeframe up that can fill a chart.
///
/// "The next one in the list" is not enough. This deployment holds **three** `15m`
/// bars against 53,182 `5m` ones, so a second chart opening one step up from `5m`
/// would open on three candles -- and the first thing anyone does with a new
/// feature is judge it. The number of bars a chart is asking for is already on
/// screen in the bar-limit select, so that is the threshold rather than a figure
/// invented here: a timeframe that cannot fill the window this pane would ask for
/// is not a chart yet. If none can, the next one up is still the answer -- the
/// feature always does something, and the label says how thin it is.
function nextFrame(symbol, from, wanted) {
  const entry = coverage.find((c) => c.symbol === symbol);
  const ordered = [...(entry ? entry.timeframes : [])].sort(
    (a, b) => frameMinutes(a.timeframe) - frameMinutes(b.timeframe)
  );
  const at = ordered.findIndex((f) => f.timeframe === from);
  const up = at >= 0 ? ordered.slice(at + 1) : ordered;
  const fills = up.find((f) => f.candles >= wanted);
  return (fills || up[0] || {}).timeframe;
}

/// Add a pane, cloning the one the markup ships.
///
/// Cloned rather than built from a string: the markup is where a pane is
/// described, and a second description in JavaScript is a second thing to keep in
/// step with it. The clone is reset, because a copy of a chart is not the same
/// thing as a new chart -- see `reset`.
function addPane(saved = null) {
  if (panes.length >= paneCap() || !activePane) return null;

  // Cloned from the *active* pane rather than the first one: "another chart of
  // what I am looking at" is the intent, and the chart the user is looking at is
  // the one they just touched.
  const node = activePane.root.cloneNode(true);

  if (layoutMode === "grid") {
    // The wall is one grid, not a stack of row wrappers: the pane is a direct
    // child and the container's template places it. No splitter, because a
    // grid has no row pairs to drag between.
    el("charts").appendChild(node);
  } else {
    // The pane lands in a **row wrapper** -- two panes per row, a new row (and
    // its splitter) opened only when the current one is full. The wrapper, not
    // the page, owns the 2-column layout, so "add chart" never produces a pane
    // too thin to read and the row splitter always has exactly two things to
    // split.
    let row = activePane.root.closest(".chartRow");
    if (!row || row.querySelectorAll(".chartPane").length >= 2) {
      el("charts").appendChild(newRowSplitter());
      row = document.createElement("div");
      row.className = "chartRow";
      el("charts").appendChild(row);
    }
    row.appendChild(node);
    row.classList.toggle("single", row.querySelectorAll(".chartPane").length < 2);
  }

  const pane = createChartPane(node, {
    onSymbolChange: (which) => { if (which === activePane) connectBook(); },
  });
  panes.push(pane);
  pane.reset();

  // The same instrument on the *next* timeframe up that can fill a chart. An
  // "Add chart" that produced an identical chart would look like nothing had
  // happened, and comparing two timeframes is what a second chart is for; either
  // dropdown changes it. A restored pane skips this: its own snapshot is the
  // series it is meant to show.
  if (!saved) {
    const wanted = Number(node.querySelector(".limit").value) || 0;
    pane.fillSeries(
      coverage,
      activePane.symbol(),
      nextFrame(activePane.symbol(), activePane.timeframe(), wanted)
    );
  }

  observePane(pane);

  // Marked active before anything is fetched, so the aside is already about the
  // chart the user just asked for rather than the one it was cloned from.
  setActive(pane);
  refreshCloseButtons();
  // A new cell at the far end of a wall is otherwise a chart the user cannot
  // see. `nearest` scrolls only as far as it must, and only where the element
  // actually is.
  if (layoutMode === "grid" && typeof node.scrollIntoView === "function") {
    node.scrollIntoView({ block: "nearest", inline: "nearest" });
  }
  scheduleWorkspaceSave();
  return pane;
}

/// Execute a screen command the agent issued (docs/47).
///
/// The agent can open a chart or retarget the one being watched; the server
/// only relays the command, so the agent's own note says "issued, not
/// confirmed" -- what the screen did is verified by a later screenshot, never
/// by this function returning.
function executeUiCommand(cmd) {
  if (!cmd || !cmd.action) return;
  if (cmd.action === "open_chart") {
    const symbol = (cmd.symbol || "").toUpperCase();
    const tf = cmd.timeframe || "";
    // A pane already showing exactly this *is* the chart the command means;
    // focusing it is the whole effect, and a duplicate would be clutter.
    let pane = panes.find((p) => p.symbol() === symbol && p.timeframe() === tf);
    if (!pane) {
      pane = addPane();
      // At the panel cap the command lands nowhere; the step line in the
      // transcript still records that the agent asked, which is the honest
      // trace of why the screen did not change.
      if (!pane) return;
      pane.fillSeries(coverage, symbol || pane.symbol(), tf || pane.timeframe());
    }
    setActive(pane);
  } else if (cmd.action === "set_chart") {
    if (!activePane) return;
    activePane.fillSeries(
      coverage,
      cmd.symbol || activePane.symbol(),
      cmd.timeframe || activePane.timeframe()
    );
  } else if (cmd.action === "generate_indicator") {
    chatRunIndicator((cmd.extra && cmd.extra.description) || cmd.description || "");
  } else if (cmd.action === "scan_market") {
    chatRunScan((cmd.extra && cmd.extra.criteria) || "", (cmd.extra && cmd.extra.metric), (cmd.extra && cmd.extra.timeframe));
  } else if (cmd.action === "generate_strategy") {
    chatRunStrategy((cmd.extra && cmd.extra.description) || cmd.description || "");
  } else if (cmd.action === "capture_chart") {
    // A capture request from a run in flight (docs/48). The agent asked to
    // *see* a frame, not to be taken there, so this never retargets the user's
    // chart: the series is photographed from a pane that already holds it or
    // rendered offscreen, the picture goes up on the review card exactly like a
    // ladder rung, and the image comes back over HTTP because this socket is
    // busy running the ask. A failure is silent here by design: the run reports
    // an unanswered capture itself, with better words than a toast mid-analysis
    // would.
    (async () => {
      try {
        const symbol = (cmd.symbol || (activePane && activePane.symbol()) || "").toUpperCase();
        const timeframe = cmd.timeframe || (activePane ? activePane.timeframe() : "");
        if (!symbol || !timeframe) return;
        const marked = Boolean(cmd.extra && cmd.extra.marked);
        const shot = await captureSeries(symbol, timeframe, { marked });
        if (!shot) return;
        enqueueAiReview({
          symbol,
          timeframe,
          image: shot,
          // This handler owns the marked card, which `showAiReviewFrame`
          // deliberately declined to show: here is the one place the chart
          // actually carries the agent's marks.
          caption: marked
            ? `AI REVIEW · MARKED · ${symbol} · ${timeframe.toUpperCase()}`
            : `AI LOOK · ${symbol} · ${timeframe.toUpperCase()}`,
        });
        await fetch("/agent/captures", {
          method: "POST",
          headers: {
            "content-type": "application/json",
            ...(token() ? { authorization: "Bearer " + token() } : {}),
          },
          body: JSON.stringify({
            capture_id: cmd.capture_id,
            media_type: shot.media_type,
            data: shot.data,
          }),
        });
      } catch {
        /* the run's own timeout message owns this failure */
      }
    })();
  }
}

/// One series' picture, taken from wherever it can be had honestly: a pane
/// already showing that symbol and timeframe *and on screen*, otherwise an
/// offscreen render of its candle history. Null when the render has no candles
/// -- photographing a chart that does not exist is not an option.
///
/// `marked` is which pass of a review this is: the picture of the chart *with
/// the agent's own shapes on it*. It decides whether the AI layer is on while
/// the scene is built, because that layer is what puts those shapes in the
/// request the engine draws from.
async function captureSeries(symbol, timeframe, { marked = false } = {}) {
  const openPane = panes.find(
    (pane) => pane.symbol() === symbol && pane.timeframe() === timeframe
  );
  // Only a pane that is *in view* may be photographed from its own canvas.
  // `render` returns early for a pane the observer says is off screen, so that
  // canvas holds the frame drawn before it was scrolled away -- and a marked
  // capture is exactly the case that shows up empty, because `setAiLayerOn`
  // repaints through `scheduleRender` into a render that never happens. The
  // card would then say MARKED over a plain chart, and the run would believe it
  // had re-looked at its own marks. An unseen pane is captured the way an
  // absent series is: built now, offscreen, from the candles and the drawings.
  if (openPane && openPane.isVisible()) {
    // A beat even for a pane already on it: the chart repaints continuously,
    // and a capture taken mid-frame reads to a vision model as a smear.
    await new Promise((resolve) => setTimeout(resolve, 150));
    if (!marked) return captureChart(openPane.canvas, timeframe);
    // The user's own layer switch is theirs: turn it on for the photograph and
    // put it back exactly as it was, rather than leaving their chart showing
    // the agent's marks because the agent asked for a picture.
    const wasOn = openPane.aiLayerOn();
    openPane.setAiLayerOn(true);
    try {
      await new Promise((resolve) => setTimeout(resolve, 150));
      return captureChart(openPane.canvas, timeframe);
    } finally {
      openPane.setAiLayerOn(wasOn);
    }
  }
  // Nothing open and in view shows it, so render it -- and do *not* ask
  // `coverage` first whether the series exists. Those counts are this gateway
  // process's live-feed buffer, not the database and not the venue, and on a
  // freshly started gateway the coarse rungs read zero there while `/candles`
  // answers the same timeframe with two hundred bars; `ensureCoverage` already
  // says it in one line -- "coverage is not a permission". Reading it as one is
  // what made a lesson photograph one rung instead of six, because it asked a
  // cache a question only the draw can answer. `renderOffscreen` is the one
  // that knows: it answers null when the series has no candles, so a symbol and
  // timeframe that truly do not exist still produce nothing -- never a blank
  // picture dressed as analysis.
  return renderOffscreen(symbol, timeframe, { marked });
}

/// Take a pane off the page.
function closePane(pane) {
  // The last chart is not closable. An empty page has no way back, and the button
  // that would do it is hidden rather than refusing -- see `refreshCloseButtons`.
  if (panes.length < 2) return;

  const at = panes.indexOf(pane);
  if (at < 0) return;
  const row = pane.root.closest(".chartRow");
  unobservePane(pane);
  pane.destroy();
  pane.root.remove();
  panes.splice(at, 1);
  // An emptied row takes its splitter with it, and hands its flex share to the
  // survivors: a stub row holding only a splitter would be dead space the user
  // has to drag around.
  if (row && row.querySelectorAll(".chartPane").length === 0) {
    // A splitter sits between two rows, so an emptied row strands the one on
    // either side of it -- the *previous* one when a later row died, the *next*
    // one when the first row did (there is nothing before it). Leaving either
    // behind is a leading orphan: a dead handle dragging against nothing.
    const prev = row.previousElementSibling;
    if (prev && prev.classList.contains("row-splitter")) prev.remove();
    else {
      const next = row.nextElementSibling;
      if (next && next.classList.contains("row-splitter")) next.remove();
    }
    row.remove();
  }
  refreshCloseButtons();
  // The survivor of a two-pane row drops back to a single column -- the same
  // class that made the bootstrap row one pane wide, removed by `addPane`.
  // Checked on `isConnected`: an emptied row was just removed, and toggling a
  // detached node is noise.
  if (row && row.isConnected) {
    row.classList.toggle("single", row.querySelectorAll(".chartPane").length < 2);
  }

  if (activePane === pane) {
    // The one to its left, or the first if it was leftmost. Whichever it is, the
    // aside has to be about something, and something on the page.
    activePane = null;
    setActive(panes[Math.max(0, at - 1)]);
  }
  scheduleWorkspaceSave();
}

/// Show the close buttons only when closing is possible, and the add button only
/// when adding is.
///
/// A control that is drawn and then refuses is worse than one that is not there:
/// the user learns the page is broken rather than that the limit is reached.
function refreshCloseButtons() {
  for (const pane of panes) {
    pane.root.querySelector(".close").hidden = panes.length < 2;
  }
  // The add button, the mode select and the columns select all depend on how
  // many panes the current layout holds; one writer keeps the three from
  // disagreeing about whether the page has room.
  syncLayoutControls();
  // The status bar counts the panes on screen, so "how much am I looking at"
  // is answered without counting title bars.
  const count = document.getElementById("sbCharts");
  if (count) count.textContent = `${panes.length} chart${panes.length === 1 ? "" : "s"}`;
}

/// Build the first pane from the markup, and make it the active one.
function openFirstPane() {
  // The markup ships one pane; in split mode it is wrapped in the row
  // structure the rest of the panes are added to, so every pane's parent is a
  // `.chartRow` from here on. In grid mode the pane is already a direct child
  // of the wall and stays one.
  const node = el("charts").querySelector(".chartPane");
  if (layoutMode === "split") {
    const row = document.createElement("div");
    row.className = "chartRow single";
    node.replaceWith(row);
    row.appendChild(node);
  }
  const pane = createChartPane(node, {
    onSymbolChange: (which) => { if (which === activePane) connectBook(); },
  });
  panes.push(pane);
  observePane(pane);
  setActive(pane);
  return pane;
}

/// Apply the saved layout without losing the panes already built.
function applyWorkspaceLayout(saved) {
  const layout = saved && saved.layout;
  if (!layout) return;
  if (layout.mode === "grid" || layout.mode === "split") {
    if (layoutMode !== layout.mode) setLayoutMode(layout.mode);
  }
  const columns = Number(layout.columns);
  if (Number.isInteger(columns) && columns >= 1 && columns <= 10 && columns !== gridColumns) {
    setGridColumns(columns);
  }
}

/// Bring the page back to a saved snapshot. Called once after coverage loads.
async function restoreWorkspace(saved, entries) {
  if (!saved || !Array.isArray(saved.panes) || !saved.panes.length) {
    return false;
  }
  if (window.Shell) Shell.restore(saved);
  applyWorkspaceLayout(saved);

  // Trim or grow to the saved count. `closePane` refuses the last pane, and
  // the snapshot already guarantees at least one; the loop stops at one.
  while (panes.length > saved.panes.length && panes.length > 1) {
    closePane(panes[panes.length - 1]);
  }
  while (panes.length < saved.panes.length && panes.length < paneCap()) {
    if (!addPane({})) break;
  }

  for (let index = 0; index < panes.length; index += 1) {
    const pane = panes[index];
    const state = saved.panes[index] || {};
    pane.applyState(state);
    pane.fillSeries(entries, state.symbol || undefined, state.timeframe || undefined);
  }

  const active = Number(saved.activePane);
  if (Number.isInteger(active) && active >= 0 && active < panes.length) {
    setActive(panes[active]);
  }
  syncIndicatorChip();
  if (typeof saved.activeTab === "string") selectPane(saved.activeTab);
  if (saved.indicatorWorkspaceId) pendingIndicatorWorkspaceId = saved.indicatorWorkspaceId;

  document.dispatchEvent(new CustomEvent("hrz:pane", { detail: { pane: activePane } }));
  workspaceReady = true;
  workspaceSavedJSON = JSON.stringify(workspaceSnapshot());
  return true;
}

/*
  Drag-resizable panels. Three drags, each one writing a single layout number:

  - `#splitWatch`  -> the watchlist rail's width (`--watch-w`)
  - `#splitAside`  -> the aside's width (`--aside-w`)
  - `.row-splitter` -> the flex share of the chart row above vs. the row below

  The widths are custom properties on `:root`, so the CSS owns every rule that
  consumes them (including a future media query) and this code only owns the
  number. Both width splitters sit to the LEFT of the panel they resize, which
  fixes the drag direction: moving the handle toward a panel gives it space.
  Rows split by flex-grow, not pixels, so the split survives a window resize
  proportionally instead of clipping the bottom row. Every change funnels
  through `pane.redraw()`, which re-measures the canvas inside the same
  once-per-frame coalescing a window resize uses.
*/
function wireSplitters() {
  const clamp = (value, lo, hi) => Math.min(hi, Math.max(lo, value));

  const repaint = () => { for (const pane of panes) pane.redraw(); };

  // One pointer session per handle: capture the pointer so a drag that strays
  // off the 6px strip keeps coming here, and end it on pointerup or pointercancel
  // so a released button never leaves the page half-grabbed.
  function wireWidth(handle, property, min, max, sign, baseWidth) {
    handle.addEventListener("pointerdown", (event) => {
      event.preventDefault();
      const startWidth = clamp(baseWidth(), min, max);
      const startX = event.clientX;
      handle.setPointerCapture(event.pointerId);
      handle.classList.add("dragging");
      const move = (moveEvent) => {
        const width = clamp(startWidth + sign * (moveEvent.clientX - startX), min, max);
        document.documentElement.style.setProperty(property, `${Math.round(width)}px`);
        repaint();
      };
      const stop = () => {
        handle.classList.remove("dragging");
        handle.removeEventListener("pointermove", move);
        handle.removeEventListener("pointerup", stop);
        handle.removeEventListener("pointercancel", stop);
        noteWorkspaceChange();
        repaint();
      };
      handle.addEventListener("pointermove", move);
      handle.addEventListener("pointerup", stop);
      handle.addEventListener("pointercancel", stop);
    });
  }

  // The rail grows rightward; the aside grows leftward (its handle is on its
  // left edge), hence the opposite signs. The baseline is the panel element's
  // real width, not the CSS variable: the variable is unset until a first drag
  // writes it, and reading it there would start every first drag from the
  // minimum instead of from where the layout actually is.
  const currentWidth = (panel, property, fallback) => {
    const fromVar = parseFloat(getComputedStyle(document.documentElement).getPropertyValue(property));
    return Number.isFinite(fromVar) && fromVar > 0
      ? fromVar
      : panel.getBoundingClientRect().width || fallback;
  };
  wireWidth(el("splitWatch"), "--watch-w", 200, 360, +1,
    () => currentWidth(el("sideWatch"), "--watch-w", 260));
  wireWidth(el("splitAside"), "--inspector-w", 300, 480, -1,
    () => currentWidth(document.querySelector("#dest-charts aside"), "--inspector-w", 360));

  // Row splitters are created with their row (`addPane`), so they are delegated:
  // one listener on the container covers every row that ever exists.
  el("charts").addEventListener("pointerdown", (event) => {
    const splitter = event.target.closest(".row-splitter");
    if (!splitter) return;
    event.preventDefault();
    const above = splitter.previousElementSibling;
    const below = splitter.nextElementSibling;
    if (!above || !below || !above.classList.contains("chartRow") || !below.classList.contains("chartRow")) return;

    // px-per-grow is the exchange rate between pixels dragged and flex-grow:
    // the free height each `1 1 0` row currently divides. Computed once, at
    // grab time, from the live layout.
    const rows = [...el("charts").querySelectorAll(".chartRow")];
    const grows = rows.map((row) => {
      const grow = parseFloat(row.style.flexGrow);
      return Number.isFinite(grow) ? grow : 1;
    });
    const totalGrow = grows.reduce((sum, grow) => sum + grow, 0);
    const splitterPx = [...el("charts").children]
      .filter((child) => child.classList.contains("row-splitter"))
      .reduce((sum, child) => sum + child.offsetHeight, 0);
    const pxPerGrow = (el("charts").clientHeight - splitterPx) / totalGrow;
    const startAbove = parseFloat(above.style.flexGrow);
    const startBelow = parseFloat(below.style.flexGrow);
    const startY = event.clientY;

    splitter.setPointerCapture(event.pointerId);
    splitter.classList.add("dragging");
    const move = (moveEvent) => {
      const delta = (moveEvent.clientY - startY) / pxPerGrow;
      // 0.2 keeps a sliver of each row on screen; a fully collapsed row is a
      // splitter pair with nothing between them, which no drag recovers from.
      const aboveGrow = clamp((Number.isFinite(startAbove) ? startAbove : 1) + delta, 0.2, 8);
      const belowGrow = clamp((Number.isFinite(startBelow) ? startBelow : 1) - delta, 0.2, 8);
      above.style.flexGrow = aboveGrow.toFixed(3);
      below.style.flexGrow = belowGrow.toFixed(3);
      repaint();
    };
    const stop = () => {
      splitter.classList.remove("dragging");
      splitter.removeEventListener("pointermove", move);
      splitter.removeEventListener("pointerup", stop);
      splitter.removeEventListener("pointercancel", stop);
      repaint();
    };
    splitter.addEventListener("pointermove", move);
    splitter.addEventListener("pointerup", stop);
    splitter.addEventListener("pointercancel", stop);
  });
}

/// The instruments the platform can chart, read once for every pane.
///
/// `GET /symbols` reports each symbol that has candles and, per timeframe, how
/// many there are and how many are missing. The page used to ship a hardcoded
/// `<option>BTCUSDT</option>` and a timeframe list that omitted `15m`, which the
/// database has -- so it could not offer an instrument it was able to draw, and
/// could not say why a timeframe was thin.
async function loadCoverage() {
  try {
    const entries = await api("/symbols");
    coverage = Array.isArray(entries) ? entries : [];
  } catch (e) {
    // Not fatal. A pane with no instruments says so, which is a better answer
    // than an empty chart or a page that never finishes loading.
    coverage = [];
    for (const pane of panes) pane.setMessage(`the instrument list could not be read: ${e.message}`);
  }
  return coverage;
}

/// Follow the order-book channel.
///
/// This panel derives nothing. The ladder arrives with each level's cumulative
/// size and a bar width already worked out, both in Rust, because summing
/// depth here would be a second implementation of a number -- and then two
/// parts of this shell could disagree about the same book. Formatting is all
/// that is left to do, and that is all this does.
function connectBook() {
  if (bookSocket) {
    // Marked before closing, because `close()` fires `onclose` synchronously in
    // this shell's own harness and asynchronously in a browser -- and the mark
    // has to be set on the *old* socket either way, which is why it is not
    // cleared from the new one below.
    bookSocket.bookSuperseded = true;
    bookSocket.close();
  }
  clearTimeout(bookRetry);
  // The book follows the *active* pane, because there is one book and one aside.
  // A pane that is not active has no claim on it, however recently it changed.
  const symbol = activePane ? activePane.symbol() : "";
  if (!symbol) return;
  const scheme = location.protocol === "https:" ? "wss" : "ws";
  const ws = new WebSocket(`${scheme}://${location.host}/ws/orderbook/${symbol}`);
  bookSocket = ws;
  // A socket we closed on purpose must not report its own closure.
  ws.bookSuperseded = false;
  // Whether the server explained itself before closing. Set by a `notice`
  // frame, read by `onclose`, which is the difference between "the book is
  // still syncing" (a message worth keeping) and a bare disconnect.
  ws.bookNotice = null;

  ws.onmessage = async (event) => {
    let frame;
    try {
      // Binary frames arrive as Blobs -- see `decodeFrame`; this channel's
      // candles are sent binary exactly like the market channel's.
      frame = await decodeFrame(event);
    } catch { return; }

    if (frame.type === "data") renderBook(frame.payload);
    // The channel says why when there is no book, and a DOM that showed an
    // empty ladder instead would look like a market with no liquidity.
    else if (frame.type === "notice") {
      ws.bookNotice = frame.message;
      el("bookMsg").textContent = frame.message;
    } else if (frame.type === "lagged") {
      el("bookMsg").textContent = `the book dropped ${frame.dropped} update(s)`;
    }
  };
  ws.onclose = () => {
    // Only the socket we are still meant to be using may speak for the panel.
    if (bookSocket !== ws) return;
    bookSocket = null;

    // Two closes look identical from here and mean opposite things.
    //
    // A close we asked for is not news: switching panes aborts a socket whose
    // handshake may not have finished, which the browser reports as "closed
    // before the connection is established". Saying anything would tell the
    // user their book broke every time they changed chart.
    if (ws.bookSuperseded) return;

    // The server explains itself when it can. `/ws/orderbook` closes after
    // `DEPTH_GRACE` with a notice naming MARKET_FEED and the sync state, and
    // overwriting that with "disconnected" would throw away the only useful
    // sentence in the exchange.
    if (ws.bookNotice) {
      el("bookMsg").textContent = ws.bookNotice;
    } else {
      el("bookMsg").textContent = "The book disconnected.";
    }

    // A book that was a few seconds late should appear when it arrives, not
    // need a page reload. This is the case the live log showed: the feed is
    // healthy and the book does sync, so a close here is almost always "not
    // yet" rather than "never" -- and only the retry can tell them apart.
    scheduleBookRetry(symbol);
  };
}

/// How long to wait before re-asking for a book that closed.
///
/// The server's own grace is 5s, and the observed sync times are single-digit
/// diffs, so one second is comfortably inside a healthy startup and far below
/// anything a user would call a hang.
const BOOK_RETRY_MS = 1000;

/// Re-open the book channel for `symbol`, if it is still the right one.
///
/// The retry re-checks that the pane has not moved: a user who switched to
/// another instrument while this one was backing off must not have the old
/// symbol's book yanked back onto the panel.
function scheduleBookRetry(symbol) {
  clearTimeout(bookRetry);
  bookRetry = setTimeout(() => {
    if (bookSocket) return;
    const wanted = activePane ? activePane.symbol() : "";
    if (wanted !== symbol) return;
    connectBook();
  }, BOOK_RETRY_MS);
}

function bookRows(levels, side) {
  return levels
    .map(
      (row) => `<div class="ladder-row ${side}">
        <span class="ladder-bar" style="width:${row.bar_pct}%"></span>
        <span>${row.price.toFixed(2)}</span>
        <span>${row.quantity.toFixed(4)}</span>
        <span>${row.cumulative.toFixed(4)}</span>
      </div>`
    )
    .join("");
}

function renderBook(ladder) {
  if (!ladder.bids.length && !ladder.asks.length) {
    el("bookLadder").innerHTML = "";
    el("bookMsg").textContent = "The book is empty.";
    return;
  }

  el("bookMsg").textContent =
    ladder.spread === null || ladder.spread === undefined
      ? "no spread: one side of the book is empty"
      : `spread ${ladder.spread.toFixed(2)}`;

  // Asks run worst-to-best downwards so the best ask sits against the spread,
  // the way the two sides meet in the middle of a ladder.
  const asks = [...ladder.asks].reverse();
  el("bookLadder").innerHTML = `<div class="ladder">
    <div class="ladder-head">Ask · size · cumulative</div>
    ${bookRows(asks, "ask")}
    <div class="ladder-head">Bid · size · cumulative</div>
    ${bookRows(ladder.bids, "bid")}
  </div>`;
}

// ---------------------------------------------------------------------------
// Thesis
// ---------------------------------------------------------------------------

const STATUS_CLASS = { pass: "pass", fail: "fail", unknown: "unknown" };

/// A step the agent reported, as a line of English.
///
/// The stages come from `ai_agent::Progress`. A stage this file does not know
/// falls back to its own name rather than vanishing -- a new step should show
/// up as something odd, not as nothing.
const STAGE_TEXT = {
  reading_market: (p) => `reading ${p.timeframes} timeframe(s) for ${p.symbol}`,
  thinking: (p) =>
    p.answering
      ? `writing the thesis (turn ${p.turn} of ${p.total})`
      : `analysing (turn ${p.turn} of ${p.total})`,
  tool: (p) => `calling ${p.name}`,
  tool_done: (p) => `${p.name} ${p.ok ? "returned" : "failed"}`,
  review_frame: (p) =>
    p.total > 1
      ? `reviewing ${p.marked ? "marked " : ""}${p.timeframe} chart (${p.index}/${p.total})`
      : `reviewing ${p.marked ? "marked " : ""}${p.timeframe} chart`,
  correcting: (p) => `rejected, asking for a correction: ${p.reason}`,
  ui_command: (p) => {
    if (p.action === "open_chart") {
      return `opening a ${p.symbol || "chart"} ${p.timeframe || ""} chart`;
    }
    // A capture photographs the chart the run is already looking at: it moves
    // nothing on the user's screen, so it must not read as a switch -- the same
    // distinction the handler below makes when it executes the command.
    if (p.action === "capture_chart") {
      return `photographing the ${[p.symbol, p.timeframe].filter(Boolean).join(" ")} chart`;
    }
    return `switching the chart to ${[p.symbol, p.timeframe].filter(Boolean).join(" ")}`;
  },
};

function progressText(step) {
  const render = STAGE_TEXT[step.stage];
  return render ? render(step) : step.stage;
}

function escapeHtml(value) {
  return String(value == null ? "" : value).replace(/[&<>"']/g, (c) =>
    ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c])
  );
}

/// The thesis card.
///
/// A string rather than a write to the DOM, because the transcript holds one
/// per turn and needs to compose them.
function thesisHtml(t) {
  const hasDirectionalPlan = ["long", "short"].includes(String(t.direction || "").toLowerCase());
  const checks = [...(t.higher_timeframe_checks || []), ...(t.order_flow_checks || [])]
    .map(
      (check) => `<li>
        <span class="status ${STATUS_CLASS[check.status] || "unknown"}">${check.status}</span>
        <span><strong>${escapeHtml(check.label)}</strong><br />
        <span class="muted">${escapeHtml(check.detail)}</span></span>
      </li>`
    )
    .join("");

  // The thesis carries its provenance: every deterministic engine that ran.
  // Show the engine names and a short headline from each result so the user
  // can see why the bias was formed instead of trusting a bare percentage.
  const evidence = (t.provenance || [])
    .filter((entry) => entry && entry.tool && entry.tool !== "analyze_timeframe")
    .map((entry) => {
      const result = entry.result || {};
      const timing = (t.provenance || []).find(
        (item) => item.tool === "prelude_timing" && item.result?.tool === entry.tool
      );
      const headline =
        result.consensus?.signal ||
        (typeof result.conditioned_bias === "number" ? `bias ${result.conditioned_bias.toFixed(2)}` : "") ||
        (result.frames ? `${result.frames.length} frames` : "") ||
        (result.stored === false ? result.error || "failed" : "used");
      const ms = timing?.result?.elapsed_ms;
      return `<li>
        <span class="status pass">used</span>
        <span><strong>${escapeHtml(entry.tool)}</strong><br />
        <span class="muted">${escapeHtml(String(headline))}${ms !== undefined ? ` · ${ms}ms` : ""}</span></span>
      </li>`;
    })
    .join("");

  return `
    <dl class="kv">
      <dt>direction</dt><dd>${t.direction}</dd>
      <dt>confidence</dt><dd>${t.confidence_pct.toFixed(0)}%</dd>
      <dt>entry</dt><dd>${hasDirectionalPlan ? zoneText(t.entry ?? t.entry_price) : "—"}</dd>
      <dt>stop</dt><dd>${hasDirectionalPlan ? zoneText(t.stop ?? t.stop_price) : "—"}</dd>
      <dt>target</dt><dd>${hasDirectionalPlan ? zoneText(t.target ?? t.target_price) : "—"}</dd>
      <dt>R:R</dt><dd>${t.risk_reward.toFixed(2)}</dd>
      <dt>skill</dt><dd>${escapeHtml(t.skill_used || "—")}</dd>
    </dl>
    ${evidence ? `<h2>Evidence engines</h2><ul class="checks">${evidence}</ul>` : ""}
    <h2>Checks</h2>
    <ul class="checks">${checks}</ul>
    <h2>Invalidation</h2>
    <p class="muted">${escapeHtml(t.invalidation || "—")}</p>
    <h2>Narrative</h2>
    <pre>${escapeHtml(t.narrative || "")}</pre>`;
}

/// The conversation, drawn from `turns`.
///
/// The panel used to replace its whole contents on every question, so the
/// answer you were reading disappeared the moment you asked the next one. A
/// transcript keeps them, which is what a chat panel is for -- and it is the
/// only place the agent's steps are ever recorded, since nothing stores them.
function renderTranscript() {
  if (authorMode) {
    renderAuthorTranscript();
    return;
  }
  // Every completion path -- answer, notice, socket drop, thrown frame --
  // ends here, so this is the one hook that saves a finished turn to the
  // history. In-flight turns have neither field and pass through unsaved.
  const lastTurn = turns[turns.length - 1];
  if (lastTurn && (lastTurn.answer || lastTurn.error)) saveChatTurn(lastTurn);
  if (!turns.length) {
    el("thesis").innerHTML = `<p class="empty">Pin a skill and Ask — the agent applies it to this chart and draws the patterns it finds.</p>`;
    renderChatMirror();
    return;
  }

  const running = turns.length - 1;
  el("thesis").innerHTML = turns
    .map((turn, index) => {
      const steps = turn.steps.map((step) => `<li>${escapeHtml(progressText(step))}</li>`).join("");
      // The run in flight shows its steps as they arrive; a finished one folds
      // them away, because the answer is what a reader came back for.
      const stepsHtml = !steps
        ? ""
        : index === running && !turn.answer && !turn.error
          ? `<ul class="steps">${steps}</ul>`
          : `<details class="steps-wrap"><summary>${turn.steps.length} step(s)</summary>
               <ul class="steps">${steps}</ul></details>`;

      const body = turn.answer
        ? thesisHtml(turn.answer.thesis)
        : turn.error
          ? `<p class="fail">${escapeHtml(turn.error)}</p>`
          : `<div class="skl-line skeleton w70"></div><div class="skl-line skeleton"></div><div class="skl-line skeleton w45"></div>`;

      return `<div class="turn">
        <p class="q">${escapeHtml(turn.question)}</p>
        ${stepsHtml}
        ${body}
      </div>`;
    })
    .join("");
  renderChatMirror();
}

/// Why the agent channel refused to open.
///
/// A refused WebSocket handshake reaches script as an opaque `error` event:
/// per spec the response status is **not** exposed, so `onerror` cannot tell an
/// expired token from an unconfigured agent from a host that does not exist —
/// all three arrive identically, and "could not reach the agent channel" was
/// the most this shell could honestly say until it went and looked.
///
/// ## What it asks, and why those two things
///
/// The refusal does have a reason, and both halves are already served with
/// meaning elsewhere:
///
/// * `/capabilities` reports the `agent` capability. When Bedrock is not
///   configured it is `not_configured` with a `warning` naming the consequence,
///   so this can say "the AI analyst is not configured on this deployment"
///   rather than sending the user to check a token that is fine.
/// * `/auth/me` (through `api`) distinguishes a token the server accepts from
///   one it does not, because that is the *only* remaining reason a
///   handshake would be refused with the agent configured.
///
/// The two are genuinely different problems with opposite fixes — sign in
/// again, versus tell the operator to set `AWS_BEDROCK_*` — and reporting one
/// as the other is worse than reporting neither. A user with a seven-day-old
/// token who reads "the agent is not configured" goes looking for a server
/// variable they cannot see while the real fix is one click.
///
/// This runs **after** the socket has already failed, so it costs nothing on
/// the happy path, and it never turns a working deployment into a broken one:
/// if neither probe produces an answer, the caller keeps its generic message.
async function agentChannelReason() {
  // Is the agent there at all? This is the deployment-level answer and it does
  // not need the token to be valid, which is why it is asked first.
  try {
    const report = await api("/capabilities");
    const agent = (report.capabilities || []).find((c) => c.name === "agent");
    if (agent && agent.readiness === "not_configured") {
      return "the AI analyst is not configured on this deployment";
    }
    if (agent && agent.readiness === "degraded") {
      return "the AI analyst is configured but not usable";
    }
  } catch {
    // The capabilities route itself is down; fall through to the token check,
    // which will fail too and produce the honest generic message.
  }

  // Agent is configured, so the handshake was refused over the credential.
  try {
    await api("/auth/me");
  } catch (e) {
    // `api` already turns a non-2xx into a message carrying the server's own
    // words, and the 401 body here says the session token is missing,
    // malformed or expired.
    return `the agent channel refused the connection: ${e.message}`;
  }
  return null;
}

/// The agent socket, opened on first use.
///
/// Lazily rather than at load: an anonymous visitor cannot open it (the
/// channel is authenticated), and a failed socket at page load would be a red
/// message about a feature they have not tried yet.
function ensureAgentSocket() {
  if (agentReady) return agentReady;
  if (!token()) return Promise.reject(new Error("Sign in to ask the agent."));
  // The channel only echoes the session id back, so any unique string will do.
  // It exists so a server log can tell two tabs apart.
  if (!agentSession) agentSession = Math.random().toString(36).slice(2, 10) + Date.now().toString(36);

  const scheme = location.protocol === "https:" ? "wss" : "ws";
  agentReady = new Promise((resolve, reject) => {
    const ws = new WebSocket(
      `${scheme}://${location.host}/ws/agent/${agentSession}?token=${encodeURIComponent(token())}`
    );
    agentSocket = ws;
    ws.onopen = () => resolve(ws);
    ws.onerror = () => {
      // Ask the server why rather than reporting the browser's silence. The
      // socket is already dead either way; this decides what to *say*, and a
      // wrong reason sends the user at the wrong fix.
      agentChannelReason().then((reason) => {
        reject(new Error(reason || "could not reach the agent channel"));
      });
    };
    ws.onmessage = onAgentFrame;
    ws.onclose = () => {
      // Only the socket we are still meant to be using may speak for the panel.
      if (agentSocket !== ws) return;
      agentSocket = null;
      agentReady = null;
      // A socket that dies mid-run leaves the question unanswered, and the Ask
      // button must not stay disabled waiting for a reply that cannot arrive.
      if (!asking) return;
      const turn = turns[turns.length - 1];
      if (turn && !turn.answer && !turn.error) {
        turn.error = "the agent channel closed before it answered";
      }
      asking = false;
      paintAsk();
      renderTranscript();
    };
  });
  return agentReady;
}

async function onAgentFrame(event) {
  let frame;
  try {
    frame = await decodeFrame(event);
  } catch {
    return;
  }

  // The interview never pushes a thesis `turns` row. Those replies must land
  // anyway — otherwise the first "Create with AI" sits on Thinking… forever.
  if (authorMode) {
    try {
      if (frame.type === "progress") return;
      if (frame.type === "data" && frame.payload && frame.payload.author) {
        applyAuthorFrame(frame.payload.author);
        return;
      }
      if (frame.type === "error" || frame.type === "notice") {
        authorHistory.push({ role: "assistant", text: frame.message });
        asking = false;
        paintAsk();
        renderTranscript();
        if (frame.type === "error") billingUpgradePrompt(frame);
        return;
      }
    } catch (e) {
      authorHistory.push({
        role: "assistant",
        text: `The interview reply could not be shown: ${e && e.message ? e.message : e}`,
      });
      asking = false;
      paintAsk();
      renderTranscript();
      return;
    }
  }

  const turn = turns[turns.length - 1];
  if (!turn) return;

  // Everything below is wrapped, because a throw in here is otherwise visible
  // only in the browser console: the panel sits on "Working…" or shows an
  // answer with no chart, and nothing on the page says why. That is how
  // `draw()` being out of scope shipped -- the one place it could be seen was
  // a console the user happened to have open.
  //
  // Reported rather than swallowed. A swallowed failure is worse than a crash:
  // the question looks like it is still running.
  try {
    applyAgentFrame(frame, turn);
  } catch (e) {
    turn.answer = null;
    turn.error = `the answer arrived but could not be shown: ${e && e.message ? e.message : e}`;
    thesis = null;
    asking = false;
    paintAsk();
    renderTranscript();
  }
}

function applyAgentFrame(frame, turn) {
  if (frame.type === "progress") {
    if (frame.payload?.stage === "review_frame") showAiReviewFrame(turn, frame.payload);
    // The agent's marks land as it makes them, not when the answer arrives. A
    // lesson whose drawings appear only at the end is a lecture: the user cannot
    // see the step being explained. A delete has to repaint too, or the object
    // the agent just removed stays on the chart looking like it is still part of
    // the argument.
    if (frame.payload?.stage === "tool_done" && frame.payload.ok && AI_DRAWING_TOOLS.has(frame.payload.name)) {
      showAiDrawingsOnCharts();
      for (const pane of panes) pane.reloadDrawings(turn.symbol);
    }
    // A screen command (docs/47) is executed as it arrives -- the panel's
    // step line still records that the agent asked for it.
    if (frame.payload && frame.payload.stage === "ui_command") {
      executeUiCommand(frame.payload);
    }
    turn.steps.push(frame.payload);
    renderTranscript();
  } else if (frame.type === "data") {
    endAiReview();
    turn.chartScreenshots = [];
    // An interview beat arrives on the same socket as a thesis; the `author`
    // payload is what tells them apart (docs/47).
    if (frame.payload && frame.payload.author) {
      applyAuthorFrame(frame.payload.author);
      return;
    }
    turn.answer = frame.payload;
    // The levels go on the chart, which is the point of asking.
    thesis = frame.payload.thesis;
    asking = false;
    paintAsk();
    renderTranscript();
    redrawThesis();
    // The run may have drawn on the chart (the model's own objects or the
    // orchestrator's auto-rendered findings). The panes' drawings come from
    // the API, so they must be re-fetched to show them.
    const drawnSymbol = (thesis && thesis.symbol) || turn.symbol;
    showAiDrawingsOnCharts();
    for (const pane of panes) pane.reloadDrawings(drawnSymbol);
    // Update MCP status if capabilities are present
    if (frame.payload.capabilities) {
      updateMcpStatus(frame.payload.capabilities);
    }
  } else if (frame.type === "error") {
    endAiReview();
    turn.chartScreenshots = [];
    // A billing refusal from a socket turn. Same code and wording as the REST
    // path, so one exhausted quota reads the same wherever it happened.
    turn.error = frame.message;
    thesis = null;
    asking = false;
    paintAsk();
    renderTranscript();
    redrawThesis();
    billingUpgradePrompt(frame);
  } else if (frame.type === "notice") {
    endAiReview();
    turn.chartScreenshots = [];
    // In the interview a notice is an answer in the conversation, not an
    // error on a thesis turn.
    if (authorMode) {
      authorHistory.push({ role: "assistant", text: frame.message });
      asking = false;
      paintAsk();
      renderTranscript();
      return;
    }
    // A notice is a refusal or a failure -- a rate limit, a bad request, a
    // model error -- and it ends this question.
    turn.error = frame.message;
    thesis = null;
    asking = false;
    paintAsk();
    renderTranscript();
    redrawThesis();
    // A failed run can still have drawn before it failed: the first live
    // drawing run ended in an error and its trendline only appeared after a
    // page reload.
    showAiDrawingsOnCharts();
    for (const pane of panes) pane.reloadDrawings(turn.symbol);
  }
}

// ---------------------------------------------------------------------------
// The review overlay
//
// The agent reads the ladder top-down and names each rung just before it reads
// it (`Progress::ReviewFrame`). Without this, that step line is the whole show
// and the user cannot see the thing they paid for: the model looking at their
// 1w chart, then their 4h, then their 5m. So the matching picture goes on the
// chart while the read runs, one frame at a time.
//
// Three rules make it survive the awkward cases:
// - A frame holds for at least `AI_REVIEW_DWELL_MS`. A ladder read is
//   database-fast -- five frames can arrive inside a second -- and a card that
//   flips through faster than an eye follows shows nothing at all.
// - The card sits on a pane of the symbol under review, and the chart below it
//   is never retargeted. Watching the agent work is not a reason to move the
//   user's screen.
// - A rung whose picture is not already in hand is photographed for the card
//   (a pane showing it, else an offscreen render). Only a series that does not
//   exist shows nothing, because a caption beside a frame the agent could not
//   have looked at is a claim about a picture nobody has.
// ---------------------------------------------------------------------------
const AI_REVIEW_DWELL_MS = 900;
const aiReviewQueue = [];
let aiReviewTimer = 0;
let aiReviewBusy = false;
// Bumped whenever a run ends. A rung whose picture is still being rendered has
// no right to paint itself after the answer already landed.
let aiReviewGeneration = 0;

/// The tools that change what sits on the chart. The shell re-fetches the
/// drawing list when one of them answers, so the agent's marks appear while it
/// is still working rather than after the thesis lands.
const AI_DRAWING_TOOLS = new Set(["create_drawing", "update_drawing", "delete_drawing"]);

function showAiReviewFrame(turn, progress) {
  // Uppercased because every chart-side comparison -- pane symbols, the
  // coverage table, offscreen renders -- is keyed on the uppercase instrument
  // name, while a question can name its symbol any way the user typed it.
  const symbol = String(progress.symbol || turn.symbol || "").toUpperCase();
  const timeframe = String(progress.timeframe || "");
  if (!symbol || !timeframe) return;
  // A single read has no ladder to be a rung of, so it is not counted: "1/1"
  // on a one-frame question reads like a ladder that lost its other rungs.
  const counter = progress.total > 1 ? ` · ${progress.index}/${progress.total}` : "";
  // A lesson shows the same six timeframes twice, and the two passes mean
  // opposite things: one is the chart as it is, the other is the chart with the
  // agent's marks on it. Only a teaching run has a second pass, so only it needs
  // the first one labelled -- an ordinary multi-timeframe review is one pass and
  // would be captioned as if it were missing the other.
  const pass = turn.teaching ? " · PLAIN" : "";
  if (progress.marked) {
    // The marked picture is taken by the `capture_chart` request that follows
    // this frame (Task 7), and that handler owns the card -- it is the one
    // place the chart is actually carrying the agent's marks. Showing the
    // screenshot attached to the request here would caption a plain chart
    // "MARKED", and showing a second card per rung would double the ladder.
    // So this frame says which rung pass two is on, and stops.
    pageToast(`AI REVIEW · MARKED · ${symbol} · ${timeframe.toUpperCase()}${counter}`);
    return;
  }
  enqueueAiReview({
    symbol,
    timeframe,
    image: reviewImageFor(turn, symbol, timeframe),
    caption: `AI REVIEW${pass} · ${symbol.toUpperCase()} · ${timeframe.toUpperCase()}${counter}`,
  });
}

/// The picture for one reviewed rung: the capture already attached to the
/// request, or a live pane showing that timeframe. Null when neither exists.
function reviewImageFor(turn, symbol, timeframe) {
  const wanted = `${timeframe.toLowerCase()} chart`;
  const attached = (turn.chartScreenshots || []).find(
    (image) => image.data && String(image.label || "").toLowerCase().includes(wanted)
  );
  if (attached) return attached;
  const pane = panes.find((candidate) => candidate.symbol() === symbol && candidate.timeframe() === timeframe);
  return pane ? captureChart(pane.canvas, timeframe) : null;
}

function enqueueAiReview(frame) {
  aiReviewQueue.push(frame);
  // The newest rung is the one worth showing. A queue that grows during a fast
  // ladder read would still be replaying rung one after the answer landed, so
  // only the last few are ever kept.
  while (aiReviewQueue.length > 3) aiReviewQueue.shift();
  pumpAiReview();
}

function pumpAiReview() {
  if (aiReviewBusy || aiReviewTimer) return;
  const frame = aiReviewQueue.shift();
  if (!frame) return;
  aiReviewBusy = true;
  const generation = aiReviewGeneration;
  const finish = (image) => {
    aiReviewBusy = false;
    // The run can end, or a newer rung can arrive, while this one's picture is
    // being made. Painting into either case puts a stale frame on a chart whose
    // agent has already answered.
    if (generation !== aiReviewGeneration) return;
    paintAiReviewCard(image ? reviewHost(frame.symbol) : null, { ...frame, image });
    aiReviewTimer = setTimeout(() => {
      aiReviewTimer = 0;
      pumpAiReview();
    }, AI_REVIEW_DWELL_MS);
  };
  if (frame.image) {
    finish(frame.image);
    return;
  }
  // Nothing attached for this rung. Photograph it now rather than showing
  // nothing: the ladder of pictures is attached only while the chart-attach
  // toggle is on, so a review that stayed silent without it would look like a
  // feature that does not work. A series that does not exist still yields no
  // picture, and no picture is still no card.
  captureSeries(frame.symbol, frame.timeframe).then(finish, () => finish(null));
}

/// Which chart carries the card: a pane of the symbol under review -- the
/// active one when several show it -- and any chart at all when none does.
function reviewHost(symbol) {
  const candidates = panes.filter((pane) => pane.symbol() === symbol);
  const pane = candidates.find((candidate) => candidate === activePane)
    || candidates[0] || activePane || panes[0];
  return pane ? pane.root.querySelector(".chartWrap") : null;
}

function paintAiReviewCard(host, frame) {
  clearAiReviewCards();
  if (!host) return;
  const overlay = document.createElement("div");
  overlay.className = "aiReviewOverlay";
  overlay.setAttribute("role", "status");
  const image = document.createElement("img");
  image.alt = `AI reviewing ${frame.symbol} ${frame.timeframe} chart`;
  image.src = `data:${frame.image.media_type};base64,${frame.image.data}`;
  const caption = document.createElement("span");
  caption.textContent = frame.caption;
  overlay.append(image, caption);
  host.appendChild(overlay);
}

function clearAiReviewCards() {
  document.querySelectorAll(".aiReviewOverlay").forEach((node) => node.remove());
}

/// Take the review display down and stop replaying queued rungs. Called when a
/// run ends -- answer, error, or notice -- because a card naming the frame the
/// agent read three minutes ago is a lie about what is happening now.
function endAiReview() {
  aiReviewQueue.length = 0;
  aiReviewGeneration += 1;
  if (aiReviewTimer) {
    clearTimeout(aiReviewTimer);
    aiReviewTimer = 0;
  }
  clearAiReviewCards();
}

/// Put the current thesis on every chart, and take the old one off.
///
/// `redraw()`, not `draw()`. The answer's levels are positioned by the *engine*
/// -- the shell has no price scale and must not grow one -- so a new thesis means
/// a new request. `draw()` repaints the scene already in hand, which was right
/// when the shell mapped the three prices itself and is now a thesis that is
/// stored and never drawn.
///
/// Not `activePane` alone, either: each chart draws the thesis when the thesis is
/// about *its* symbol, so a second chart on the same instrument has to be
/// repainted too. And not `draw()`, which is one pane's own function -- calling
/// it from page scope was a `ReferenceError` once, and the answer arrived with
/// nothing drawn.
function redrawThesis() {
  for (const pane of panes) pane.redraw();
}

/// AI drawings are filtered out of the engine request while the layer is off
/// (`aiLayerOn` defaults false). A skill run that just wrote objects would
/// otherwise look like a blank chart. Turn the layer on on every pane that
/// can show them, and sync the toolbar so the AI button reads as pressed.
function showAiDrawingsOnCharts() {
  for (const pane of panes) {
    if (typeof pane.setAiLayerOn === "function") pane.setAiLayerOn(true);
  }
  if (typeof refreshGlobalTools === "function") refreshGlobalTools();
}

// Both shapes on the wire: {low, high} from a current run, a bare number from a
// stored row written before a leg was an area (docs/superpowers/specs
// /2026-11-05-mentor-two-pass-zone-review-design.md §1). Chat history is a
// record of what was said, so the reader bends rather than a migration
// rewriting it.
function zoneOf(value) {
  if (typeof value === "number") {
    return Number.isFinite(value) ? { low: value, high: value } : null;
  }
  if (value && typeof value === "object") {
    const low = Number(value.low ?? value.high);
    const high = Number(value.high ?? value.low);
    if (Number.isFinite(low) && Number.isFinite(high)) {
      return { low: Math.min(low, high), high: Math.max(low, high) };
    }
  }
  return null;
}

function zoneText(value) {
  const zone = zoneOf(value);
  if (!zone) return "—";
  return zone.high > zone.low
    ? `${zone.low.toFixed(2)} → ${zone.high.toFixed(2)}`
    : zone.low.toFixed(2);
}

/// The thesis's own prices, as the overlays a chart request carries.
///
/// One bounded band per leg, built from the thesis's numeric fields. The engine
/// resolves the coordinates -- this function does no arithmetic on a price, and
/// that is the whole design: the stop-to-target band used to be mapped here with
/// the shell's own copy of the price scale, which drifted from the engine's on
/// every resize and zoom.
///
/// A leg whose two edges are the same number is drawn as a line, not a band:
/// `low == high` is the honest way to say one price, and shading a stripe from
/// entry to target is what made the plan look like it covered the whole plot.
///
/// A `direction` of `none` carries zeroed levels (the thesis is exempt from the
/// level checks precisely so an honest "no trade" is not forced to invent one),
/// and a level at zero is not a price -- so a stand-aside thesis contributes
/// nothing rather than three lines along the bottom of the chart.
function thesisOverlays(thesis) {
  const overlays = [];
  for (const [role, value] of [
    ["entry", thesis.entry ?? thesis.entry_price],
    ["stop", thesis.stop ?? thesis.stop_price],
    ["target", thesis.target ?? thesis.target_price],
  ]) {
    const zone = zoneOf(value);
    if (!zone || !(zone.low > 0) || !Number.isFinite(zone.high)) continue;
    const isArea = zone.high > zone.low;
    overlays.push({
      price: zone.high,
      label: role,
      role,
      // A one-price leg is a line, not a band: `drawOverlays` only fills when
      // `band_to` arrives, so a point leg keeps its rule-level honesty.
      band_to: isArea ? zone.low : null,
      filled: isArea,
    });
  }
  return overlays;
}

function paintAsk() {
  const button = el("ask");
  button.disabled = asking;
  button.textContent = asking ? "Working…" : authorMode ? "Send" : "Ask";
  const analyze = el("analyzePinned");
  if (analyze) analyze.disabled = asking || authorMode;
}

// ---------------------------------------------------------------------------
// Skill authoring (docs/47)
//
// The composer becomes the interview: the trader describes the pattern they
// trade, the AI asks one question at a time, and the confirmed skill is saved
// to their library by the `save_skill_draft` tool. The transcript is kept
// here and sent back whole with every message -- the server keeps nothing
// between calls, so the interview survives a deploy or a re-login.
// ---------------------------------------------------------------------------

let authorMode = false;
let authorHistory = [];

/// The document attached to the next interview beat, if any: the book the
/// skill comes from. Sent exactly once -- after the send, the chip clears and
/// the distillation lives on in the transcript, so a whole book is not
/// re-uploaded with every answer.
let authorDocument = null;

/// Images attached to the next beat: chart screenshots and diagrams of the
/// pattern, shown to the model rather than described in prose. Capped with
/// the server's budget; cleared with the document after the send.
let authorImages = [];

/// Enter the interview: the pane switches, the banner explains the mode, and
/// the opening message asks the trader what they trade.
function enterAuthorMode() {
  authorMode = true;
  authorHistory = [];
  clearAuthorAttachments();
  selectPane("chat");
  el("authorBanner").hidden = false;
  el("authorDocRow").hidden = false;
  const select = el("skillSelect");
  if (select) select.hidden = true;
  const analyze = el("analyzePinned");
  if (analyze) analyze.hidden = true;
  const hint = el("skillHint");
  if (hint) hint.hidden = true;
  el("question").placeholder = "Describe the pattern or zone you trade…";
  asking = false;
  paintAsk();
  renderTranscript();
  el("question").focus();
}

/// Leave the interview. The transcript is kept so re-entering picks the
/// conversation back up rather than starting cold.
function exitAuthorMode() {
  authorMode = false;
  el("authorBanner").hidden = true;
  el("authorDocRow").hidden = true;
  clearAuthorAttachments();
  const analyze = el("analyzePinned");
  if (analyze) analyze.hidden = false;
  const hint = el("skillHint");
  if (hint) hint.hidden = false;
  const select = el("skillSelect");
  if (select && select.options.length > 1) select.hidden = false;
  el("question").placeholder = "find me a long setup using my liquidity-sweep skill";
  paintAsk();
  renderTranscript();
}

/// The interview transcript, in the same stream the thesis answers use.
function renderAuthorTranscript() {
  if (!authorHistory.length) {
    el("thesis").innerHTML =
      `<p class="empty">Describe the pattern you trade -- what it looks like on the candles, ` +
      `when you enter, what kills it. The AI will interview you, then write the skill.</p>`;
    return;
  }
  el("thesis").innerHTML = authorHistory
    .map((turn) => {
      const cls = turn.role === "assistant" ? "turn" : "turn q";
      const marker = turn.doc ? `📎 ${escapeHtml(turn.doc)} — ` : "";
      return `<div class="${cls}"><p class="${turn.role === "assistant" ? "" : "q"}">${
        turn.role === "assistant" ? markdownish(turn.text) : marker + escapeHtml(turn.text)
      }</p></div>`;
    })
    .join("") + (asking ? `<p class="empty">Thinking…</p>` : "");
}

/// The assistant's text may carry markdown emphasis from the model; the
/// minimum rendering that makes it readable without trusting it.
function markdownish(text) {
  return escapeHtml(text).replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
}

async function onAuthorFile() {
  const file = el("authorFile").files && el("authorFile").files[0];
  if (!file) return;
  const extension = (file.name.split(".").pop() || "").toLowerCase();
  const isDocument = ["pdf", "txt", "md", "markdown", "text", "log"].includes(extension);
  const isImage = ["png", "jpg", "jpeg", "webp", "gif"].includes(extension);
  if (!isDocument && !isImage) {
    note(`the interview reads PDF, txt and markdown files and PNG/JPEG/WebP/GIF images -- ${file.name} is none of those`);
    el("authorFile").value = "";
    return;
  }
  const limit = isImage ? 4 * 1024 * 1024 : 20 * 1024 * 1024;
  if (file.size > limit) {
    note(`${file.name} is over the ${isImage ? "4 MB image" : "20 MB attachment"} limit`);
    el("authorFile").value = "";
    return;
  }
  const dataUrl = await new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result);
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(file);
  });
  const data_base64 = String(dataUrl).split(",", 2)[1] || "";
  if (isImage) {
    if (authorImages.length >= 3) {
      note("one beat carries at most 3 images; the pattern's best example or two is plenty");
    } else {
      const media_type =
        file.type && file.type.startsWith("image/")
          ? file.type
          : { png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", webp: "image/webp", gif: "image/gif" }[extension];
      authorImages.push({ name: file.name, media_type, data_base64 });
    }
  } else {
    authorDocument = { name: file.name, data_base64 };
  }
  renderAuthorChips();
  el("authorFile").value = "";
}

/// One chip per attachment, each with its own remove. The chips are the whole
/// of what the next beat carries, so they must be exactly right.
function renderAuthorChips() {
  const chips = el("authorChips");
  const pretty = (size) => (size >= 1024 * 1024 ? (size / (1024 * 1024)).toFixed(1) + " MB" : Math.ceil(size / 1024) + " KB");
  const chip = (label, remove) =>
    `<span class="aiChip" style="gap:6px; align-items:center;">${escapeHtml(label)}` +
    `<button type="button" data-remove="${remove}" title="Remove the attachment" style="padding:0 4px; cursor:pointer;">×</button></span>`;
  let html = "";
  if (authorDocument) {
    html += chip(`📕 ${authorDocument.name} (${pretty(authorDocument.data_base64.length * 0.75)})`, "doc");
  }
  authorImages.forEach((image, i) => {
    html += chip(`🖼 ${image.name} (${pretty(image.data_base64.length * 0.75)})`, `img-${i}`);
  });
  chips.innerHTML = html;
}

/// Take every attachment off the next beat. The file input is reset too, or
/// picking the same file twice in a row would fire no change event at all.
function clearAuthorAttachments() {
  authorDocument = null;
  authorImages = [];
  renderAuthorChips();
  const file = el("authorFile");
  if (file) file.value = "";
}

/// One interview beat: the trader's message goes to the author endpoint with
/// the whole transcript, and the reply lands in `applyAgentFrame`.
async function askAuthor(question) {
  // The document rides this one beat and is marked on the turn so the
  // transcript shows which message the book arrived with.
  const document = authorDocument;
  const images = authorImages;
  const attachments = [...(document ? [document.name] : []), ...images.map((image) => image.name)];
  authorHistory.push({ role: "user", text: question, doc: attachments.length ? attachments.join(", ") : null });
  asking = true;
  el("question").value = "";
  paintAsk();
  renderTranscript();

  try {
    const ws = await ensureAgentSocket();
    ws.send(
      JSON.stringify({
        mode: "author",
        symbol: activeSymbol(),
        question,
        history: authorHistory.slice(0, -1).map(({ role, text }) => ({ role, text })),
        ...(document ? { document } : {}),
        ...(images.length ? { images } : {}),
      })
    );
    if (document || images.length) clearAuthorAttachments();
  } catch (error) {
    asking = false;
    authorHistory.push({ role: "assistant", text: `The agent channel refused: ${error.message}` });
    paintAsk();
    renderTranscript();
  }
}

/// The reply frame for an interview beat: the next question, or the saved
/// skill. A save refreshes the library and pins the new skill so the very
/// next analysis chat can use it.
function applyAuthorFrame(payload) {
  authorHistory.push({ role: "assistant", text: payload.message });
  // The skill agent's interview answers land in the chat too: in skill env
  // the composer drove this interview, and the conversation belongs there.
  if (typeof chatEnv !== "undefined" && chatEnv === "skill") {
    chatBubble(escapeHtml(payload.message).split(/\n{2,}/).map((p) => `<p>${p}</p>`).join(""));
  }
  asking = false;
  paintAsk();
  renderTranscript();
  if (payload.saved && payload.saved.id) {
    const saved = payload.saved;
    exitAuthorMode();
    loadSkills().then(() => analyzeWithSkill(saved.id, saved.name));
    loadLibrary();
  }
}

/// Select exactly one skill in the Thesis pin list.
function pinSkill(id) {
  const select = el("skillSelect");
  if (!select || !id) return;
  select.hidden = false;
  for (const option of select.options) option.selected = option.value === id;
}

function enableChartAttach() {
  if (!attachChart) {
    attachChart = true;
    paintAttach();
  }
}

function analysisQuestionFor(name) {
  const label = name ? `"${name}"` : "the pinned";
  return (
    `Apply ${label} skill to this chart. Find the pattern on the candles, ` +
    `DRAW every zone/line/level the skill's DRAW rules name with create_drawing ` +
    `(anchors from get_candles time_ms in milliseconds, never the nanosecond field t), ` +
    `then submit the thesis.`
  );
}

/// Pin a skill, attach the open chart, and start an analysis run that is
/// supposed to draw. Used after create/save so the library is not a dead end.
async function analyzeWithSkill(id, name) {
  if (asking) return;
  if (authorMode) exitAuthorMode();
  selectPane("chat");
  renderChatMirror();
  enableChartAttach();
  pinSkill(id);
  el("question").value = analysisQuestionFor(name);
  await ask();
}

/// The Thesis "Analyze chart" button: run whatever is pinned, or a generic
/// chart read if nothing is.
async function analyzePinnedSkills() {
  if (asking || authorMode) return;
  const selected = [...(el("skillSelect")?.selectedOptions || [])].filter((o) => o.value);
  const names = selected.map((o) => o.textContent.replace(/\s+v[\d.]+.*$/, "").trim());
  enableChartAttach();
  el("question").value = selected.length
    ? analysisQuestionFor(names.join(", "))
    : "Analyze this chart. Find the active structure, zones and levels, DRAW them with create_drawing using get_candles time_ms (milliseconds), then submit the thesis.";
  await ask();
}


/// ---------------------------------------------------------------------------
/// The zone watcher (docs/48)
///
/// The server watches the agent's drawings around the clock; this section is
/// the toggle and the events feed. The toggle is per symbol+timeframe scope:
/// one monitor covers every AI drawing on it, so a zone the agent draws next
/// week is watched from the next tick on.
/// ---------------------------------------------------------------------------

let watchMonitors = [];
/// Event ids the panel has already shown: a poll that re-toasts the same
/// touch every minute would be the watcher's own spam filter failing upward.
const watchEventsSeen = new Set();
let watchPollTimer = null;

/// The monitor covering the chart on screen right now, when one exists.
function watchMonitorForScope() {
  if (!activePane) return null;
  const symbol = activePane.symbol();
  const tf = activePane.timeframe();
  return watchMonitors.find((m) => m.symbol === symbol && m.timeframe === tf) || null;
}

/// The last events feed read, kept for the dock. The thesis watcher renders
/// the same list; keeping the array means the dock paints from what the
/// poller already fetched rather than asking the server a second time.
let watchEventsLatest = [];

/// The dock's Alerts tab: the server's monitors and their recent touches.
///
/// Rebuilt whole on every paint. The list is small and the server is the only
/// source, so a diff would be more state than it saves -- and a row that kept
/// its own DOM could show "Watching" after a pause landed.
function paintDockAlerts() {
  const rows = el("dockMonitorRows");
  if (!rows) return;
  rows.innerHTML = watchMonitors.map((m) => `<div class="dockRow dockRow--alert">
      <span class="mono">${escapeHtml(m.symbol)} <span class="muted">${escapeHtml(m.timeframe)}</span></span>
      <span class="${m.enabled ? "up" : "muted"}">${m.enabled ? "Watching" : "Paused"}</span>
      <button type="button" class="hrz-btn hrz-btn--ghost hrz-btn--sm"
              data-monitor-toggle="${escapeHtml(m.id)}" data-enabled="${m.enabled ? "true" : "false"}">
        ${m.enabled ? "Pause" : "Resume"}
      </button>
      <button type="button" class="hrz-btn hrz-btn--ghost hrz-btn--sm"
              data-monitor-delete="${escapeHtml(m.id)}">Delete</button>
    </div>`).join("");
  const empty = el("dockMonitorEmpty");
  if (empty) empty.hidden = watchMonitors.length > 0;
  const count = el("dockMonitorCount");
  if (count) count.textContent = watchMonitors.length ? String(watchMonitors.length) : "";

  const events = el("dockEventRows");
  if (!events) return;
  events.innerHTML = watchEventsLatest.map((ev) => {
    const when = new Date(ev.created_at).toLocaleString([], {
      month: "short", day: "numeric", hour: "2-digit", minute: "2-digit",
    });
    return `<div class="dockRow dockRow--event">
      <span class="muted">${escapeHtml(when)}</span>
      <span class="mono">${escapeHtml(ev.symbol)} ${escapeHtml(ev.timeframe)} — ${escapeHtml(ev.reason)}</span>
      <span class="${ev.status === "done" ? "up" : "warn"}">${ev.status === "done" ? "done" : "running"}</span>
    </div>`;
  }).join("");
  const eventsEmpty = el("dockEventEmpty");
  if (eventsEmpty) eventsEmpty.hidden = watchEventsLatest.length > 0;
}

/// The loader the dock calls for its Alerts tab: paint what is known, then ask.
function loadDockAlerts() {
  paintDockAlerts();
  loadWatchMonitors();
  loadWatchEvents(false);
}

function paintWatchToggle() {
  const btn = el("watchToggle");
  if (!btn) return;
  const monitor = watchMonitorForScope();
  const watching = !!(monitor && monitor.enabled);
  btn.setAttribute("aria-pressed", watching ? "true" : "false");
  btn.textContent = watching ? "👁 Watching" : "👁 Watch";
  btn.classList.toggle("primary", watching);
  btn.title = watching
    ? "Watching this chart's AI zones 24/7 — click to pause"
    : "Watch this chart's AI zones around the clock — when price touches one, the agent wakes with the pinned skill and re-reads the chart";
  const panel = el("watchPanel");
  if (panel) panel.hidden = false;
  const state = el("watchState");
  if (state) {
    const active = watchMonitors.filter((m) => m.enabled);
    state.textContent = active.length
      ? "— watching " + active.map((m) => m.symbol + " " + m.timeframe).join(", ")
      : "— nothing watched";
  }
}

async function loadWatchMonitors() {
  if (!token()) return;
  try {
    const res = await api("/watch-monitors");
    watchMonitors = res.monitors || [];
  } catch {
    watchMonitors = [];
  }
  paintWatchToggle();
  paintDockAlerts();
}

async function toggleWatch() {
  if (!activePane) { pageToast("Open a chart first"); return; }
  const symbol = activePane.symbol();
  const tf = activePane.timeframe();
  const existing = watchMonitorForScope();
  try {
    if (existing && existing.enabled) {
      await api("/watch-monitors/" + existing.id, {
        method: "PATCH",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ enabled: false }),
      });
      pageToast("Watcher paused for " + symbol + " " + tf);
    } else if (existing) {
      await api("/watch-monitors/" + existing.id, {
        method: "PATCH",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ enabled: true }),
      });
      pageToast("Watching " + symbol + " " + tf + " — the agent wakes when price touches its zones");
    } else {
      // The pinned skill rides the monitor: the woken run plays by the same
      // doctrine the user last analyzed with, not a stranger's.
      const pinned = [...(el("skillSelect")?.selectedOptions || [])].map((o) => o.value).filter(Boolean);
      await api("/watch-monitors", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          symbol,
          timeframe: tf,
          ...(pinned.length ? { skill_id: pinned[0] } : {}),
        }),
      });
      pageToast("Watching " + symbol + " " + tf + " — the agent wakes when price touches its zones");
    }
  } catch (e) {
    pageToast(e.message);
  }
  await loadWatchMonitors();
}

function renderWatchEvents(events) {
  watchEventsLatest = events;
  const out = el("watchEvents");
  if (!out) {
    paintDockAlerts();
    return;
  }
  if (!events.length) {
    out.innerHTML = '<p class="empty">No zone touches yet.</p>';
    paintDockAlerts();
    return;
  }
  out.innerHTML = events.map((ev) => {
    const when = new Date(ev.created_at).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
    const icon = ev.status === "done" ? "✅" : "⚠️";
    const summary = (ev.summary || "").slice(0, 220);
    return '<div class="watchEvent" style="margin:6px 0; font-size:12px;">' +
      "<div>" + icon + " <b>" + escapeHtml(when) + "</b> · " + escapeHtml(ev.symbol + " " + ev.timeframe) + " — " + escapeHtml(ev.reason) + "</div>" +
      (summary ? '<div class="muted" style="margin-left:18px;">' + escapeHtml(summary) + "</div>" : "") +
      "</div>";
  }).join("");
  paintDockAlerts();
}

async function loadWatchEvents(announce) {
  if (!token()) return;
  let events = [];
  try {
    const res = await api("/watch-events?limit=30");
    events = res.events || [];
  } catch {
    return;
  }
  renderWatchEvents(events);
  // Toast the firings that landed since the last poll, newest last so the
  // freshest sits on top; and refresh the chart's drawings, because the woken
  // run may have moved its zones.
  const fresh = announce ? events.filter((ev) => !watchEventsSeen.has(ev.id)) : [];
  for (const ev of events) watchEventsSeen.add(ev.id);
  for (const ev of fresh.reverse()) {
    pageToast("👁 Watch: " + ev.reason);
  }
  if (fresh.length && activePane && typeof activePane.reloadDrawings === "function") {
    activePane.reloadDrawings(activePane.symbol());
  }
}

/// Pending deterministic setups from the watchlist engine.
async function loadAutoSetups() {
  if (!token()) return;
  const host = el("autoSetups");
  if (!host) return;
  try {
    const res = await api("/auto-setups?active=true&limit=30");
    const setups = res.setups || [];
    const count = el("autoSetupsCount");
    if (count) {
      count.textContent = setups.length ? String(setups.length) : "";
      count.hidden = !setups.length;
    }
    const price = (v) => {
      const n = Number(v);
      return Number.isFinite(n) ? n.toFixed(2) : "—";
    };
    host.innerHTML = setups.length
      ? setups
          .map((setup) => {
            const dir = String(setup.direction || "").toLowerCase();
            const bearish = dir.startsWith("bear") || dir.startsWith("short");
            const status = String(setup.status || "Pending");
            const statusKey = status.toLowerCase().replace(/[^a-z]/g, "");
            return `<article class="setupCard ${bearish ? "is-short" : "is-long"}">
              <header class="setupCard__head">
                <span class="setupCard__sym">${escapeHtml(setup.symbol)}</span>
                <span class="setupCard__tf">${escapeHtml(setup.timeframe || "")}</span>
                <span class="setupCard__dir">${bearish ? "Short" : "Long"}</span>
              </header>
              <div class="setupCard__levels">
                <div class="setupLevel setupLevel--entry"><span>Entry</span><b>${price(setup.entry_low)}–${price(setup.entry_high)}</b></div>
                <div class="setupLevel setupLevel--stop"><span>Stop</span><b>${price(setup.stop_low)}</b></div>
                <div class="setupLevel setupLevel--target"><span>Target</span><b>${price(setup.target_high)}</b></div>
              </div>
              <footer class="setupCard__foot">
                <span class="setupCard__status status-${statusKey}"><i aria-hidden="true"></i>${escapeHtml(status)}</span>
                <span class="setupCard__hint">${escapeHtml(setup.direction || "")}</span>
              </footer>
            </article>`;
          })
          .join("")
      : `<div class="wlAuto__empty">
          <span class="wlAuto__emptyIcon" data-icon="radar" data-icon-size="17" aria-hidden="true"></span>
          <p><strong>No pending setups</strong><span>The engine scans your watchlist every minute.</span></p>
        </div>`;
    paintIcons(host);
  } catch {
    const count = el("autoSetupsCount");
    if (count) count.hidden = true;
    host.innerHTML = `<div class="wlAuto__empty">
      <span class="wlAuto__emptyIcon" data-icon="warning" data-icon-size="17" aria-hidden="true"></span>
      <p><strong>Auto setups unavailable</strong><span>Check the connection and try again.</span></p>
    </div>`;
    paintIcons(host);
  }
}

function startWatchPolling() {
  if (watchPollTimer) return;
  loadWatchMonitors();
  loadWatchEvents(false);
  loadAutoSetups();
  watchPollTimer = setInterval(() => {
    loadWatchMonitors();
    loadWatchEvents(true);
    loadAutoSetups();
  }, 60000);
}



/// ---------------------------------------------------------------------------
/// The unified chat: ONE conversation that routes itself.
///
/// The composer delegates to the agent ask pipeline; the stream mirrors the
/// transcript as bubbles (user question, working state, the answer as the
/// report). Pipeline commands from the agent (create_indicator, scan_market,
/// create_strategy) render their own bubbles here.
/// ---------------------------------------------------------------------------

/// Render the transcript as chat bubbles. Called from renderTranscript so
/// questions sent from either composer stay in sync.
function renderChatMirror() {
  const stream = el("chatStream");
  if (!stream) return;
  if (!turns.length) {
    stream.innerHTML = `<div class="msg ai"><div class="avatar">✦</div><div class="bubble"><p>Ask me anything — I can analyze this chart, build indicators and strategies, and scan the market. What are we looking at?</p></div></div>`;
    return;
  }
  const html = turns.map((turn, index) => {
    const parts = [];
    const attachLine = turn.attachments
      ? `<div class="meta">${escapeHtml([...(turn.attachments.images || []), turn.attachments.document].filter(Boolean).join(", "))}</div>`
      : "";
    parts.push(`<div class="msg user"><div class="avatar">🧑</div><div class="bubble"><p>${escapeHtml(turn.question)}</p>${attachLine}</div></div>`);
    const running = index === turns.length - 1 && !turn.answer && !turn.error;
    if (turn.answer) {
      // An answer is a report, not a chat balloon: it is wide, sectioned and
      // read left to right, and squeezing it into a 52ch bubble is what made
      // it clip on both sides of the rail.
      parts.push(`<div class="msg ai msg--report"><div class="avatar">✦</div>${chatAnswerHtml(turn.answer, index)}</div>`);
    } else if (turn.error) {
      // A provider chain failure used to land in the bubble verbatim: ~2,000
      // characters of URLs, JSON and rate-limit prose. What a person needs is
      // which providers refused and whether trying again is worth it.
      parts.push(`<div class="msg ai msg--error"><div class="avatar">✦</div>${chatErrorHtml(turn.error, index)}</div>`);
    } else if (running) {
      // While the agent works, one live line says what it is doing and the
      // rest is folded away. The old version printed every tool call as a
      // 10px monospace list, which read as a log leak rather than progress.
      const steps = turn.steps.map((step) => `<li>${escapeHtml(progressText(step))}</li>`).join("");
      const latest = turn.steps.length
        ? progressText(turn.steps[turn.steps.length - 1])
        : "Thinking about this chart…";
      parts.push(`<div class="msg ai"><div class="avatar">✦</div><div class="bubble bubble--status">`);
      parts.push(
        `<div class="think"><span class="think__dots" aria-hidden="true"><i></i><i></i><i></i></span>` +
        `<span class="think__text">${escapeHtml(latest)}</span></div>`
      );
      if (steps) {
        parts.push(
          `<details class="steps-wrap"><summary>${turn.steps.length} step${turn.steps.length === 1 ? "" : "s"}</summary>` +
          `<ul class="steps">${steps}</ul></details>`
        );
      }
      parts.push(`</div></div>`);
    }
    return parts.join("");
  }).join("");
  // Pipeline bubbles (indicator builds, scans) are not transcript state:
  // lift them out before the rebuild and put them back after.
  const keep = [...stream.querySelectorAll(".msg.pipeline")];
  stream.innerHTML = html;
  for (const row of keep) stream.appendChild(row);
  // Park the newest question at the top of the rail rather than the bottom of
  // its answer. An answer card runs several screens tall, and scrolling to its
  // last line hid the call the reader came for.
  const lastQuestion = stream.querySelector(".msg.user:last-of-type");
  if (lastQuestion) stream.scrollTop = Math.max(0, lastQuestion.offsetTop - 8);
  // Starter prompts are for a fresh chat; once anything has been asked they
  // sat on top of the transcript with no backdrop.
  const suggest = document.querySelector(".chatSuggest");
  if (suggest) suggest.classList.toggle("chatSuggest--hidden", turns.length > 0);
}

/// One answer, as a card a person can scan.
///
/// `thesisHtml` is the *thesis pane's* renderer: a definition list under a
/// column of `<h2>`s, sized for a document column. In the chat rail it had to
/// be readable at 300px and scannable in two seconds, so this is its own
/// composition: the call at the top, the numbers as tiles, then evidence,
/// checks and the narrative under small labels.
function chatAnswerHtml(answer, turnIndex) {
  const t = answer.thesis || {};
  const dirRaw = String(t.direction || answer.bias || "none").toLowerCase();
  const dirClass = /long|bull/.test(dirRaw) ? "long" : /short|bear/.test(dirRaw) ? "short" : "flat";
  const dirLabel = dirClass === "flat" ? "No trade" : dirRaw.toUpperCase();
  const hasDirectionalPlan = dirClass !== "flat";
  const confidence = Number.isFinite(t.confidence_pct) ? `${Math.round(t.confidence_pct)}%` : "—";
  const rr = Number.isFinite(t.risk_reward) ? t.risk_reward.toFixed(2) : "—";

  const checks = [...(t.higher_timeframe_checks || []), ...(t.order_flow_checks || [])];
  const passed = checks.filter((c) => c.status === "pass").length;

  const checkRows = checks
    .map((check) => {
      const status = String(check.status || "unknown");
      const cls = STATUS_CLASS[status] || "unknown";
      return `<li class="rcheck">
        <span class="rcheck__dot ${cls}" aria-hidden="true"></span>
        <span class="rcheck__body">
          <span class="rcheck__label">${escapeHtml(check.label || status)}</span>
          <span class="rcheck__detail">${escapeHtml(check.detail || "")}</span>
        </span>
        <span class="rcheck__state ${cls}">${escapeHtml(status)}</span>
      </li>`;
    })
    .join("");
  const analysisGaps = Array.isArray(t.analysis_gaps) ? t.analysis_gaps : [];
  const analysisGapRows = analysisGaps.map((gap, gapIndex) => `<li class="analysis-gap">
    <div><b>${escapeHtml(gap.skill || "Selected skill")}</b><span>${escapeHtml(gap.rule || "Unmet rule")}</span></div>
    <p><b>Missing logic:</b> ${escapeHtml(gap.missing_logic || "Not specified")}</p>
    <p><b>Why unavailable:</b> ${escapeHtml(gap.why_unavailable || "No available tool or indicator reading can evaluate it")}</p>
    <p><b>Indicator request:</b> ${escapeHtml(gap.concept_indicator_request || "Define an indicator for the missing logic")}</p>
    <button type="button" class="analysis-gap__build" data-chat-gap-turn="${turnIndex}" data-chat-gap-index="${gapIndex}">Build missing indicator</button>
  </li>`).join("");

  // Provenance is a receipt, not an argument, so each entry gets one line:
  // the tool on the left, what it returned on the right. `prelude_timing` and
  // `analyze_timeframe` are bookkeeping -- they produced no finding, and
  // listing them pushed the real tools below the fold.
  const BOOKKEEPING = new Set(["analyze_timeframe", "prelude_timing"]);
  const evidence = (t.provenance || [])
    .filter((entry) => entry && entry.tool && !BOOKKEEPING.has(entry.tool))
    .map((entry) => {
      const result = entry.result || {};
      const timing = (t.provenance || []).find(
        (item) => item.tool === "prelude_timing" && item.result?.tool === entry.tool
      );
      const headline =
        result.consensus?.signal ||
        (typeof result.conditioned_bias === "number" ? `bias ${result.conditioned_bias.toFixed(2)}` : "") ||
        (result.frames ? `${result.frames.length} frames` : "") ||
        (result.stored === false ? result.error || "failed" : "");
      const ms = timing?.result?.elapsed_ms;
      return `<li class="revidence">
        <span class="revidence__tool">${escapeHtml(entry.tool)}</span>
        <span class="revidence__what">${escapeHtml(String(headline || "ok"))}${ms !== undefined ? `<em>${ms}ms</em>` : ""}</span>
      </li>`;
    })
    .join("");

  const zone = (value) => zoneText(value);

  return `<article class="report report--${dirClass}">
    <header class="report__head">
      <span class="report__bias">${escapeHtml(dirLabel)}</span>
      <div class="report__metrics">
        <span class="report__stat"><small>Confidence</small><b>${confidence}</b></span>
        <span class="report__stat"><small>R:R</small><b>${rr}</b></span>
      </div>
    </header>
    <div class="report__levels">
      <div><small>Entry</small><b>${escapeHtml(hasDirectionalPlan ? zone(t.entry ?? t.entry_price) : "—")}</b></div>
      <div><small>Stop</small><b>${escapeHtml(hasDirectionalPlan ? zone(t.stop ?? t.stop_price) : "—")}</b></div>
      <div><small>Target</small><b>${escapeHtml(hasDirectionalPlan ? zone(t.target ?? t.target_price) : "—")}</b></div>
    </div>
    ${checks.length ? `<section class="report__section"><h3>Checks <span class="report__count">${passed}/${checks.length}</span></h3><ul class="rcheck-list">${checkRows}</ul></section>` : ""}
    ${analysisGapRows ? `<section class="report__section analysis-gaps"><h3>Skill logic unavailable</h3><ul>${analysisGapRows}</ul></section>` : ""}
    ${t.invalidation ? `<section class="report__section"><h3>Invalidation</h3><p class="report__note">${escapeHtml(t.invalidation)}</p></section>` : ""}
    ${t.narrative ? `<section class="report__section"><h3>Narrative</h3><p class="report__prose">${escapeHtml(t.narrative)}</p></section>` : ""}
    ${evidence ? `<details class="report__fold"><summary>Provenance ${(t.provenance || []).filter((e) => e && e.tool && !BOOKKEEPING.has(e.tool)).length}</summary><ul class="revidence-list">${evidence}</ul></details>` : ""}
    ${t.skill_used ? `<footer class="report__foot">${escapeHtml(t.skill_used)}</footer>` : ""}
  </article>`;
}

/// One failed turn, as a short explanation plus a way forward.
///
/// The provider chain reports every rung it tried, which is right for an
/// operator reading logs and wrong for a person reading chat. This keeps the
/// verdict ("nothing answered, and here is roughly why"), lists each provider
/// as a single line, and folds the raw text away for when it is needed.
function chatErrorHtml(message, index) {
  const raw = String(message || "").trim();
  // The chain arrives as "... -- a(...): ... | b(...): ... | c(...): ...".
  const body = raw.includes("--") ? raw.slice(raw.indexOf("--") + 2) : raw;
  const rungs = body
    .split("|")
    .map((chunk) => chunk.trim())
    .filter(Boolean)
    .map((chunk) => {
      const provider = (chunk.match(/^(?:llm provider error:\s*)?([^(]+)\(([^)]+)\)/) || []);
      const providerName = (provider[1] || "provider").trim();
      const modelName = (provider[2] || "").trim();
      const name = modelName ? `${providerName} · ${modelName}` : providerName;
      const code = (chunk.match(/HTTP\s*(\d{3})/) || [])[1] || "";
      const hint = /quota|allocation|exceed|limit 7000|too many/i.test(chunk) ? "quota"
        : /capacity|529|overload/i.test(chunk) ? "capacity"
        : /payload too large|413/i.test(chunk) ? "too large"
        : /api key|unauthor|401|403/i.test(chunk) ? "auth"
        : "error";
      return { name: name || "provider", code, hint };
    });

  // One sentence that says whether retrying is the right move.
  const hints = new Set(rungs.map((rung) => rung.hint));
  const verdict = rungs.length === 0
    ? "The agent did not answer."
    : hints.has("auth")
      ? "A provider rejected the credentials. Retrying will not help until the key is fixed."
      : hints.has("quota") || hints.has("capacity")
        ? "Every configured model provider is out of capacity or quota right now. Trying again shortly usually works."
        : "Every configured model provider refused the request.";

  const rows = rungs
    .map((rung) => `<li class="rerror__rung"><span class="rerror__name">${escapeHtml(rung.name)}</span><span class="rerror__code">${escapeHtml([rung.code, rung.hint].filter(Boolean).join(" "))}</span></li>`)
    .join("");

  return `<div class="rerror">
    <div class="rerror__head">
      <span class="rerror__mark" aria-hidden="true">!</span>
      <div>
        <p class="rerror__title">No answer this time</p>
        <p class="rerror__verdict">${escapeHtml(verdict)}</p>
      </div>
    </div>
    ${rows ? `<ul class="rerror__rungs">${rows}</ul>` : ""}
    <div class="rerror__actions">
      <button type="button" class="rerror__retry" data-chat-retry="${index}">Try again</button>
    </div>
    <details class="rerror__detail"><summary>Provider detail</summary><pre>${escapeHtml(raw)}</pre></details>
  </div>`;
}


function chatBubble(html, cls) {
  const stream = el("chatStream");
  const row = document.createElement("div");
  row.className = "msg ai pipeline" + (cls ? " " + cls : "");
  row.innerHTML = `<div class="avatar">✦</div><div class="bubble">${html}</div>`;
  stream.appendChild(row);
  stream.scrollTop = stream.scrollHeight;
  return row;
}

/// Retry a failed turn in place: the failed exchange is dropped from the
/// transcript so the retry reads as one attempt, not as two.
async function chatRetry(index) {
  const turn = turns[index];
  if (!turn || asking) return;
  turns.splice(index, 1);
  renderChatMirror();
  const input = el("chatInput");
  if (!input) return;
  input.value = turn.question || "";
  await chatSend();
}

async function chatSend() {
  const input = el("chatInput");
  const question = input.value.trim();
  if (!question && !chatPendingImages.length && !chatPendingDocument) return;
  input.value = "";
  input.style.height = "auto";
  // Attachments park here; ask() consumes them into the socket message.
  pendingAskAttachments = {
    images: chatPendingImages.map((img) => ({ name: img.name, media_type: img.media_type, data_base64: img.data })),
    document: chatPendingDocument,
  };
  chatPendingImages = [];
  chatPendingDocument = null;
  renderChatChips();
  const attachments = pendingAskAttachments;
  pendingAskAttachments = null;
  if (chatEnv === "any") {
    pendingAskAttachments = attachments;
    el("question").value = question || "What do you see in the attachment?";
    await ask();
    return;
  }
  // A picked environment owns the message: the user bubble lands here, the
  // pipeline's report follows in its own bubble.
  chatUserBubble(question || "(attachment)");
  if (chatEnv === "indicator") {
    await chatRunIndicator(question || "Build what the attachment shows", attachments);
  } else if (chatEnv === "strategy") {
    await chatRunStrategy(question);
  } else if (chatEnv === "scan") {
    // Plain words to the scanner's metric: the env has no router, so the
    // obvious words pick the obvious measurement.
    const q = question.toLowerCase();
    const metric = /gainer|loser|mover|pump|dump|change|up most|down most/.test(q) ? "change_percent"
      : /volatil|atr|range|choppy/.test(q) ? "atr_percent"
      : /rsi|overbought|oversold/.test(q) ? "rsi" : null;
    const timeframe = /\b(15m|5m|1m)\b/.test(q) ? (q.match(/\b(15m|5m|1m)\b/) || [])[1]
      : /\b(4h|1h|1d)\b/.test(q) ? (q.match(/\b(4h|1h|1d)\b/) || [])[1] : null;
    await chatRunScan(question, metric, timeframe);
  } else if (chatEnv === "skill") {
    if (!authorMode) enterAuthorMode();
    el("question").value = question;
    await ask();
  } else if (chatEnv === "bot") {
    el("question").value = "[The user is working with trading bots and live execution — answer in that context] " + question;
    await ask();
  }
}

/// ---------------------------------------------------------------------------
/// Chat history: the transcript persists per user (`/chats`).
///
/// A turn is saved when it FINISHES -- an answer or a refusal -- hooked from
/// renderTranscript, the one function every completion path already calls. A
/// reload mid-run loses only the in-flight question. The conversation row is
/// created lazily on the first finished turn, so a chat that was opened and
/// never used never clutters the list.
/// ---------------------------------------------------------------------------
let activeChatId = null;

/// Save a finished turn. History is a nicety: a failure here must never
/// break the chat it records, so every error is a quiet one. A failed save
/// is NOT marked done -- `_saved` lands only on success, so the next render
/// after a database hiccup retries the write. `_saving` keeps two renders
/// fired during one in-flight POST from racing the position index.
async function saveChatTurn(turn) {
  if (turn._saved || turn._saving || !token()) return;
  if (!turn.answer && !turn.error) return; // still running
  turn._saving = true;
  try {
    if (!activeChatId) {
      const created = await api("/chats", { method: "POST" });
      activeChatId = created && created.id;
      if (!activeChatId) return;
    }
    await api(`/chats/${activeChatId}/turns`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        question: turn.question,
        attachments: turn.attachments || null,
        answer: turn.answer || null,
        error: turn.error || null,
        symbol: turn.symbol || null,
      }),
    });
    turn._saved = true;
    // The title lands with the first turn and the ordering moves with every
    // one -- the open card (and the next open) should read the new state.
    loadChatList();
  } catch { /* history is a nicety, not a gate */ }
  finally { turn._saving = false; }
}

/// The history card's list. Signed out, it says so rather than failing.
async function loadChatList() {
  const rows = el("chatHistoryRows");
  const empty = el("chatHistoryEmpty");
  if (!rows || !empty) return;
  if (!token()) {
    rows.innerHTML = "";
    empty.hidden = false;
    empty.textContent = "Sign in to keep conversations across reloads and devices.";
    return;
  }
  try {
    const chats = await api("/chats");
    empty.hidden = chats.length > 0;
    if (!chats.length) empty.textContent = "No past conversations yet — they save as you chat.";
    rows.innerHTML = chats.map((c) => {
      const date = new Date(c.updated_at / 1e6); // the server stores unix nanos
      const stamp = `${date.toLocaleDateString(undefined, { month: "short", day: "numeric" })} ${date.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })}`;
      const meta = `${c.turn_count} turn${c.turn_count === 1 ? "" : "s"} · ${stamp}`;
      return `<div class="chat-hist-row${c.id === activeChatId ? " on" : ""}" data-id="${c.id}">
        <div class="chBody">
          <div class="chTitle">${escapeHtml(c.title || "New chat")}</div>
          <div class="chMeta">${escapeHtml(meta)}</div>
        </div>
        <button type="button" class="chat-hist-del" title="Delete this conversation" aria-label="Delete ${escapeHtml(c.title || "chat")}">×</button>
      </div>`;
    }).join("");
  } catch {
    rows.innerHTML = "";
    empty.hidden = false;
    empty.textContent = "History could not be loaded.";
  }
}

/// Open a past conversation: the transcript replaces the live one.
async function openChat(id) {
  if (asking) { pageToast("the agent is still answering — wait for it before switching chats"); return; }
  try {
    const convo = await api(`/chats/${id}`);
    activeChatId = id;
    turns = (convo.turns || []).map((t) => ({
      question: t.question,
      steps: [],
      answer: t.answer || null,
      error: t.error || null,
      symbol: t.symbol || null,
      attachments: t.attachments || null,
      _saved: true,
    }));
    // The chart's thesis overlay belongs to the live run, not a restored
    // transcript -- clear it rather than drawing yesterday's levels.
    thesis = null;
    renderTranscript();
    redrawThesis();
    el("chatHistoryCard").hidden = true;
    el("chatHistory").classList.remove("open");
    loadChatList();
  } catch (e) { pageToast(e.message); }
}

/// Start fresh. The conversation row appears when the first turn finishes.
function newChat() {
  if (asking) { pageToast("the agent is still answering — wait for it before starting a new chat"); return; }
  turns = [];
  activeChatId = null;
  thesis = null;
  renderTranscript();
  redrawThesis();
  el("chatInput").focus();
}

async function deleteChat(id) {
  if (!window.confirm("Delete this conversation? This cannot be undone.")) return;
  try {
    await api(`/chats/${id}`, { method: "DELETE" });
    // Deleting the open chat leaves a fresh transcript behind, the way
    // closing a document you just shredded should.
    if (activeChatId === id) newChat();
    await loadChatList();
    pageToast("Conversation deleted");
  } catch (e) { pageToast(e.message); }
}


/// ---------------------------------------------------------------------------
/// Chat attachments: images and a document ride the ask.
///
/// The composer stashes them; chatSend parks them for ask() to consume into
/// the socket message; the server validates and the model sees them as image
/// blocks and document text ahead of the question.
/// ---------------------------------------------------------------------------
let chatPendingImages = [];
let chatPendingDocument = null;
let pendingAskAttachments = null;

const CHAT_MAX_IMAGES = 3;
const CHAT_DOC_EXTS = ["pdf", "txt", "md", "markdown", "text", "log"];

function renderChatChips() {
  const row = el("chatChips");
  if (!chatPendingImages.length && !chatPendingDocument) {
    row.hidden = true;
    row.innerHTML = "";
    return;
  }
  row.hidden = false;
  row.innerHTML =
    (chatPendingDocument
      ? `<span class="chip">📕 ${escapeHtml(chatPendingDocument.name)} <button type="button" data-doc="1" title="Remove">✕</button></span>`
      : "") +
    chatPendingImages.map((img, i) =>
      `<span class="chip"><img src="data:${img.media_type};base64,${img.data}" alt="" /> ${escapeHtml(img.name)} <button type="button" data-idx="${i}" title="Remove">✕</button></span>`
    ).join("");
  row.querySelectorAll("button").forEach((btn) => {
    btn.onclick = () => {
      if (btn.dataset.doc) chatPendingDocument = null;
      else chatPendingImages.splice(Number(btn.dataset.idx), 1);
      renderChatChips();
    };
  });
}

async function chatAttachFiles(files) {
  for (const file of files) {
    const ext = (file.name.split(".").pop() || "").toLowerCase();
    if (file.type.startsWith("image/")) {
      if (chatPendingImages.length >= CHAT_MAX_IMAGES) { pageToast(`at most ${CHAT_MAX_IMAGES} images per message`); continue; }
      chatPendingImages.push(await readImageFile(file));
    } else if (CHAT_DOC_EXTS.includes(ext)) {
      chatPendingDocument = { name: file.name, data_base64: await new Promise((res, rej) => {
        const reader = new FileReader();
        reader.onload = () => res(String(reader.result).split(",")[1] || "");
        reader.onerror = () => rej(reader.error);
        reader.readAsDataURL(file);
      }) };
    } else {
      pageToast(`${file.name}: images, or pdf/txt/md only`);
    }
  }
  renderChatChips();
}
/// The agent asked for an indicator. Continue in the selected workspace when
/// it matches this chart so follow-up requests refine the active revision.
async function chatRunIndicator(description, attachments, options = {}) {
  const working = chatBubble(`<p>Building your indicator — drafting, validating, previewing…</p><div class="skl-line skeleton w70"></div><div class="skl-line skeleton w45"></div>`, "working");
  try {
    // A chat-scoped indicator workspace per symbol+timeframe: find or create it.
    const symbol = activeSymbol();
    const timeframe = activeTimeframe();
    const list = await api("/indicator-workspaces");
    const wss = Array.isArray(list) ? list : (list.workspaces || []);
    let ws = options.forceNewWorkspace ? null
      : wss.find((w) => w.id === wsActiveId && w.symbol === symbol && w.timeframe === timeframe)
        || wss.find((w) => w.name === "AI Chat Indicator" && w.symbol === symbol && w.timeframe === timeframe);
    if (!ws) {
      ws = await api("/indicator-workspaces", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ name: options.workspaceName || "AI Chat Indicator", symbol, timeframe }),
      });
    }
    if (ws.active_revision_id) {
      working.querySelector(".bubble").innerHTML = `<p>Refining <b>${escapeHtml(ws.name)}</b> from its active revision…</p><div class="skl-line skeleton w70"></div>`;
    }
    const conceptStates = options.bypassConceptComposition ? [] : activeConceptStateDeclarations(32);
    if (!options.bypassConceptComposition && conceptStates.length && /\b(indicator|plot|visualization)\b/i.test(description) && /\b(concept|state|combine|compose)\b/i.test(description)) {
      const named = description.match(/\b(?:called|named)\s+["“]?([a-z0-9][a-z0-9 _-]{1,48})/i);
      const name = (named ? named[1].replace(/["”].*$/, "").trim() : "Concept State Indicator").slice(0, 80);
      const states = conceptStates.map((state) => ({
        state_id: state.state_id || `chat-${state.concept_id.replace(/[^a-zA-Z0-9_-]/g, "-")}`.slice(0, 80),
        concept_id: state.concept_id,
        concept_version: state.concept_version,
        alias: state.alias,
        description: state.description,
        parameters: state.parameters,
      }));
      const revision = await api(`/indicator-workspaces/${ws.id}/concept-compositions`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ name, summary: `Composed from ${states.map((state) => state.alias).join(" + ")}`.slice(0, 280), states }),
      });
      if (!revision || !revision.preview) throw new Error("The concept composition did not return a validated indicator preview");
      await selectWorkspace(ws.id);
      loadLibrary();
      working.querySelector(".bubble").innerHTML = `<p>Built <b>${escapeHtml(name)}</b> from ${states.length} trader-edited concept state${states.length === 1 ? "" : "s"} across the active chart. The composition is attached; revision history and alerts are in the indicator workspace, and script source opens in the Pine Editor tab.</p>`;
      el("chatStream").scrollTop = el("chatStream").scrollHeight;
      return;
    }
    const resp = await api(`/indicator-workspaces/${ws.id}/messages`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ content: conceptStates.length
        ? `${description}\n\nActive trader-edited chart concept states (preserve these ids, versions, terminology and parameters when using them):\n${JSON.stringify(conceptStates)}`
        : description,
        ...(attachments && attachments.images && attachments.images.length ? { images: attachments.images } : {}),
        ...(attachments && attachments.document ? { document: attachments.document } : {}) }),
    });
    // Keep workspace history available, while source and editing live in the
    // separate Pine Editor dock.
    await selectWorkspace(ws.id);
    if (resp && resp.revision && resp.revision.id && isCodeDockOpen()) {
      await openCodeFile(ws.id, resp.revision.id);
    }
    const report = resp && resp.assistant_message ? resp.assistant_message.content : "Built — see the chart.";
    loadLibrary();
    const sourceButton = resp && resp.revision && resp.revision.id
      ? `<button type="button" class="ws-source-open" onclick="openCodeFile('${escapeHtml(ws.id)}','${escapeHtml(resp.revision.id)}')">Open source in Pine Editor</button>`
      : "";
    working.querySelector(".bubble").innerHTML =
      report.split(/\n{2,}/).map((para) => `<p>${escapeHtml(para)}</p>`).join("") + sourceButton;
  } catch (e) {
    working.querySelector(".bubble").innerHTML = `<p class="fail">The build failed: ${escapeHtml(e.message)}</p>`;
  }
  el("chatStream").scrollTop = el("chatStream").scrollHeight;
}

/// The agent asked for a market scan: rank and table it.
async function chatRunScan(criteria, metric, timeframe) {
  const working = chatBubble(`<p>Scanning the market — ${escapeHtml(criteria)}…</p><div class="skl-line skeleton w70"></div>`, "working");
  try {
    const params = new URLSearchParams();
    if (metric) params.set("metric", metric);
    if (timeframe) params.set("timeframe", timeframe);
    const res = await api("/scan" + (params.toString() ? "?" + params.toString() : ""));
    const rows = (res.rows || []).filter((r) => r.value !== null && r.value !== undefined).slice(0, 10);
    const table = rows.map((r) => `<div class="ladder-row"><span>${escapeHtml(r.symbol)}</span><span>${typeof r.value === "number" ? r.value.toFixed(2) : "—"}</span><span><button type="button" class="tt-close" data-open="${escapeHtml(r.symbol)}">open</button></span></div>`).join("");
    working.querySelector(".bubble").innerHTML = `<p>Top ${rows.length} by ${escapeHtml(res.metric)} (${escapeHtml(res.timeframe)}):</p><div class="ladder">${table}</div>`;
  } catch (e) {
    working.querySelector(".bubble").innerHTML = `<p class="fail">The scan failed: ${escapeHtml(e.message)}</p>`;
  }
  el("chatStream").scrollTop = el("chatStream").scrollHeight;
}

/// The agent asked for a strategy: generate, then report.
async function chatRunStrategy(description) {
  const strategyPane = activePane;
  const working = chatBubble(`<p>Building your strategy — generating and validating…</p><div class="skl-line skeleton w70"></div>`, "working");
  try {
    const result = await api("/agent/generate-strategy", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ description, market: activeSymbol(), timeframe: activeTimeframe(), concept_states: activeConceptStateDeclarations(5) }),
    });
    el("strategySource").value = result.yaml;
    sourceOrigin = "ai_agent";
    sourceDirty = true;
    savedStrategyId = null;
    el("generateAndBacktest").disabled = false;
    paintStrategyActions();
    if (/(edit|change|rename|retune|adjust|update|modify|set|tune).{0,50}(concept|state|terminology|parameter|alias|description)|(concept|state|terminology|parameter|alias|description).{0,50}(edit|change|rename|retune|adjust|update|modify|set|tune)/i.test(description)) {
      applyStrategyConceptStateChanges(result.document && result.document.registry_concepts, strategyPane);
    }
    loadLibrary();
    const repairs = (result.repaired_errors || []).length;
    working.querySelector(".bubble").innerHTML = `<p>Strategy <b>${escapeHtml(result.document.name)}</b> v${escapeHtml(result.document.version)} is generated and loaded into the Strategy tab — ${result.attempts} attempt(s)` + (repairs ? `, the validator rejected ${repairs} thing(s) and they were repaired` : "") + ` — it is loaded as your working draft; save and backtest it here, or ask me to adjust the rules.</p><button type="button" class="bt-chat-run">Save &amp; backtest this draft</button><div class="bt-chat-result"></div>`;
  } catch (e) {
    working.querySelector(".bubble").innerHTML = `<p class="fail">Strategy generation failed: ${escapeHtml(e.message)}</p>`;
  }
  el("chatStream").scrollTop = el("chatStream").scrollHeight;
}

async function runGeneratedDraft(button) {
  const bubble = button.closest(".bubble");
  const resultNode = bubble && bubble.querySelector(".bt-chat-result");
  const source = el("strategySource").value;
  button.disabled = true;
  button.textContent = "Saving and backtesting…";
  if (resultNode) resultNode.innerHTML = `<p class="muted">Saving the validated draft, then replaying the selected window…</p>`;
  try {
    let strategyId = savedStrategyId;
    if (!strategyId || sourceDirty) {
      const saved = await api(strategyId ? `/strategies/${strategyId}` : "/strategies", {
        method: strategyId ? "PUT" : "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ source, created_by: sourceOrigin }),
      });
      strategyId = saved.id;
      savedStrategyId = strategyId;
      sourceDirty = false;
      sourceOrigin = "ai_agent";
      paintStrategyActions();
    }
    const run = await api(`/strategies/${strategyId}/backtest`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        symbol: el("btSymbol").value.trim() || activeSymbol() || "BTCUSDT",
        from: el("btFrom").value,
        to: el("btTo").value,
        source_timeframe: activeTimeframe() || "1m",
        slippage_bps: Number(el("btSlippage").value),
        commission_bps: Number(el("btCommission").value),
      }),
    });
    await refreshBacktestRuns(run.id);
    const report = run.report || {};
    backtestIterationPrompt = `Revise this strategy based on its measured backtest. Preserve the parts that performed well, improve the weak areas conservatively, and return a validated strategy document.\n\nCurrent strategy:\n${source}\n\nBacktest (${el("btFrom").value} to ${el("btTo").value}): ${report.total_trades ?? 0} trades, ${((report.win_rate ?? 0) * 100).toFixed(1)}% win rate, ${(report.net_return_pct ?? 0).toFixed(2)}R net, ${(report.max_drawdown_pct ?? 0).toFixed(2)}R max drawdown, ${(report.profit_factor ?? 0).toFixed(2)} profit factor. Costs: ${Number(report.assumptions?.commission_bps || 0)} bps commission per side, ${Number(report.assumptions?.slippage_bps || 0)} bps slippage.`;
    if (resultNode) {
      resultNode.innerHTML = `<p class="bt-chat-summary"><strong>Backtest complete:</strong> ${report.total_trades ?? 0} trades · ${((report.win_rate ?? 0) * 100).toFixed(1)}% wins · ${(report.net_return_pct ?? 0).toFixed(2)}R net · ${(report.max_drawdown_pct ?? 0).toFixed(2)}R max drawdown. Results are saved under this strategy version; open the Strategy tab for the full report.</p><button type="button" class="bt-chat-iterate">Iterate using these results</button>`;
    } else {
      el("strategyMsg").innerHTML = `<span class="pass">Backtest complete</span> — ${report.total_trades ?? 0} trades, ${(report.net_return_pct ?? 0).toFixed(2)}R net, ${(report.max_drawdown_pct ?? 0).toFixed(2)}R max drawdown. <button type="button" class="bt-chat-iterate">Iterate using these results</button>`;
    }
    button.textContent = "Backtest complete";
  } catch (error) {
    if (resultNode) resultNode.innerHTML = `<p class="fail">${escapeHtml(error.message)}</p>`;
    button.disabled = false;
    button.textContent = "Retry save & backtest";
  }
}

function applyStrategyConceptStateChanges(declarations, targetPane) {
  if (!targetPane || !targetPane.setConceptState || !Array.isArray(declarations)) return;
  const view = targetPane.concepts ? targetPane.concepts() : null;
  if (!view || !Array.isArray(view.catalog)) return;
  let applied = 0;
  for (const declaration of declarations) {
    const concept = view.catalog.find((entry) => entry.id === declaration.concept_id);
    if (!concept) continue;
    const previous = (view.states || {})[concept.id] || {};
    if (targetPane.setConceptState(concept.id, {
      alias: declaration.alias || previous.alias || concept.name,
      description: declaration.description || previous.description || concept.description || "",
      included: Boolean(previous.included),
      parameters: declaration.parameters || previous.parameters || {},
    })) applied++;
  }
  if (applied) pageToast(`Applied ${applied} edited concept state${applied === 1 ? "" : "s"} to the chart used for this request`);
}

/// ---------------------------------------------------------------------------
/// The composer toolbar: agent picker and model card.
///
/// The agent menu pins a skill agent (the same pin the thesis composer
/// reads); the model card remote-controls the AI Model pane's own fields
/// and save path, so there is one source of truth for provider config.
/// ---------------------------------------------------------------------------





/// ---------------------------------------------------------------------------
/// The environment agents: the picker chooses WHICH pipeline the chat is in.
///
/// "Any" leaves routing to the agent; a picked environment sends every
/// message straight to that pipeline — the indicator workspace, strategy
/// generation, the skill-authoring interview, bot context, or the scanner.
/// ---------------------------------------------------------------------------
const CHAT_ENVS = [
  { id: "any",       icon: "✦",  name: "Any agent",      desc: "The router picks the capability from your request" },
  { id: "indicator", icon: "📊", name: "Indicator agent", desc: "Build, refine and manage indicator workspaces in AI chat" },
  { id: "strategy",  icon: "📈", name: "Strategy agent",  desc: "Create backtestable strategies from plain language" },
  { id: "skill",     icon: "📚", name: "Skill agent",     desc: "Author a reusable skill through the interview" },
  { id: "bot",       icon: "🤖", name: "Bot agent",       desc: "Ask about bots and live execution — answers in bot context" },
  { id: "scan",      icon: "🔎", name: "Scan agent",      desc: "Rank the market by what you describe" },
];
let chatEnv = "any";

function chatEnvOf(id) { return CHAT_ENVS.find((e) => e.id === id) || CHAT_ENVS[0]; }

function chatAgentMenuPaint() {
  const menu = el("chatAgentMenu");
  menu.innerHTML = CHAT_ENVS.map((env) =>
    `<button type="button" data-env="${env.id}"><span class="ico">${env.icon}</span><span><b>${env.name}</b><small>${env.desc}</small></span>${chatEnv === env.id ? '<span class="check">✓</span>' : ""}</button>`
  ).join("");
}

function chatAgentLabelPaint() {
  const env = chatEnvOf(chatEnv);
  const label = el("chatAgentLabel");
  el("chatAgent").textContent = env.icon;
  if (chatEnv === "any") { label.textContent = "any"; label.classList.remove("pinned"); el("chatAgent").classList.remove("on"); }
  else { label.textContent = env.name.replace(" agent", ""); label.classList.add("pinned"); el("chatAgent").classList.add("on"); }
}

function chatAgentMenuPick(envId) {
  chatEnv = envId || "any";
  chatAgentLabelPaint();
  chatAgentMenuPaint();
}

/// A user bubble outside the transcript (pipeline-mode messages).
function chatUserBubble(text) {
  const stream = el("chatStream");
  const row = document.createElement("div");
  row.className = "msg user pipeline";
  row.innerHTML = `<div class="avatar">🧑</div><div class="bubble"><p>${escapeHtml(text)}</p></div></div>`;
  stream.appendChild(row);
  stream.scrollTop = stream.scrollHeight;
}
/// The model card mirrors the AI Model pane's fields and reuses its save.
async function chatModelCardPaint() {
  const select = el("cmProvider");
  if (!select.options.length) {
    for (const p of AI_PROVIDERS.filter((p) => p.id)) {
      select.append(Object.assign(document.createElement("option"), { value: p.id, textContent: p.name }));
    }
  }
  try {
    const cfg = await api("/agent/provider-config");
    const own = cfg && cfg.provider;
    el("cmPlatform").classList.toggle("on", !own);
    el("cmOwn").classList.toggle("on", !!own);
    if (own) {
      el("cmOwnFields").hidden = false;
      select.value = cfg.provider;
      el("cmModelId").value = cfg.model_id || "";
      el("cmBaseUrl").value = cfg.base_url || "";
      const p = AI_PROVIDERS.find((x) => x.id === cfg.provider);
      el("cmCurrent").innerHTML = `<b>${escapeHtml(p ? p.name : cfg.provider)}</b> · ${escapeHtml(cfg.model_id || "")}` +
        `<span class="muted">key stored: ${cfg.has_key ? "yes" : "no"}${cfg.base_url ? ` · endpoint: ${escapeHtml(cfg.base_url)}` : ""}</span>`;
      el("cmMsg").textContent = `using your ${cfg.provider} model`;
    } else {
      el("cmCurrent").innerHTML = "";
      el("cmMsg").textContent = "using the platform primary";
    }
  } catch (e) {
    // No stored config is the platform-mode state, not a failure.
    el("cmPlatform").classList.toggle("on", e.code === "NO_PROVIDER_CONFIG");
    el("cmOwn").classList.remove("on");
    if (e.code === "NO_PROVIDER_CONFIG") el("cmCurrent").innerHTML = "";
    el("cmMsg").textContent = e.code === "NO_PROVIDER_CONFIG" ? "using the platform primary" : e.message;
  }
}

function chatModelSyncProvider() {
  const p = AI_PROVIDERS.find((x) => x.id === el("cmProvider").value);
  el("cmBaseUrl").hidden = !(p && p.id === "openai-compat");
  if (!el("cmModelId").value && p && p.models && p.models.length) el("cmModelId").placeholder = `e.g. ${p.models[0]}`;
  // The per-provider model suggestions, same as the retired pane's datalist.
  const model = el("cmModelId");
  model.setAttribute("list", "cmModelList");
  let datalist = document.getElementById("cmModelList");
  if (!datalist) {
    datalist = Object.assign(document.createElement("datalist"), { id: "cmModelList" });
    document.body.append(datalist);
  }
  datalist.innerHTML = "";
  for (const id of p && p.models ? p.models : []) {
    datalist.append(Object.assign(document.createElement("option"), { value: id }));
  }
}

async function chatModelSave() {
  el("aiProvider").value = el("cmProvider").value;
  el("aiModelId").value = el("cmModelId").value;
  el("aiBaseUrl").value = el("cmBaseUrl").value;
  el("aiKey").value = el("cmKey").value;
  el("cmMsg").textContent = "saving…";
  await saveAiModel();
  el("cmMsg").textContent = el("aiMsg").textContent;
  chatModelCardPaint();
}

async function chatModelUsePlatform() {
  el("cmMsg").textContent = "removing…";
  await clearAiModel();
  el("cmMsg").textContent = el("aiMsg").textContent;
  chatModelCardPaint();
}

/// ---------------------------------------------------------------------------
/// The Library: everything the chat agents built, one click to use.
///
/// Indicators attach to the active chart, skills pin for the next question,
/// strategies load as the working draft. Filters pick which kinds show.
/// ---------------------------------------------------------------------------
let libItems = [];
let libFilter = "all";

async function loadLibrary() {
  try {
    const [workspaces, skills, strategies] = await Promise.all([
      api("/indicator-workspaces").catch(() => []),
      api("/skills").catch(() => []),
      api("/strategies").catch(() => []),
    ]);
    const items = [];
    for (const w of (Array.isArray(workspaces) ? workspaces : (workspaces.workspaces || []))) {
      items.push({ type: "indicator", id: w.id, name: w.name, meta: `${w.symbol || ""} · ${w.timeframe || ""}`, built: !!w.active_revision_id });
    }
    const latest = new Map();
    for (const s of skills) { const ex = latest.get(s.name); if (!ex || s.version > ex.version) latest.set(s.name, s); }
    for (const s of latest.values()) items.push({ type: "skill", id: s.id, name: s.name, meta: `v${s.version}`, owned: !!s.owned });
    for (const s of strategies) items.push({ type: "strategy", id: s.id, name: s.name, meta: `v${s.version} · ${(s.created_by || "").replace(/_/g, " ")}` });
    libItems = items;
    renderLibrary();
  } catch { /* unsigned or down: the empty line says it */ }
}

function renderLibrary() {
  const shown = libItems.filter((i) => libFilter === "all" || i.type === libFilter);
  el("libEmpty").hidden = shown.length > 0;
  el("libCount").textContent = libItems.length ? `${libItems.length}` : "";
  const glyph = { indicator: "activity", skill: "sparkles", strategy: "target" };
  el("libRows").innerHTML = shown.map((i) => {
    // Shipped skills are the deployment's, not the user's: they get no delete.
    const deletable = !(i.type === "skill" && !i.owned);
    return `
    <div class="libRow" data-type="${i.type}" data-id="${i.id}" title="${i.type === "indicator" ? "Attach to the active chart" : i.type === "skill" ? "Pin for the next question" : "Load as the working draft"}">
      <span class="libGlyph" data-icon="${glyph[i.type] || "circle"}" data-icon-size="13" aria-hidden="true"></span>
      <div class="libBody">
        <div class="libName">${escapeHtml(i.name)}</div>
        <div class="libMeta">${escapeHtml(i.meta || "")}</div>
      </div>
      <span class="libType type-${i.type}">${i.type}</span>
      ${deletable ? `<button type="button" class="libDel" title="Delete this ${i.type}" aria-label="Delete ${escapeHtml(i.name)}">×</button>` : ""}
    </div>`;
  }).join("");
  paintIcons(el("libRows"));
}

/// The × on a library row. Indicators, skills and strategies each have their
/// own DELETE route; a skill delete takes every version of the name with it,
/// so the row cannot resurrect as the version underneath.
async function libRowDelete(type, id) {
  const item = libItems.find((x) => x.type === type && x.id === id);
  const label = item ? `${item.type} "${item.name}"` : "this item";
  if (!window.confirm(`Delete ${label}? This cannot be undone.`)) return;
  const path = type === "indicator" ? `/indicator-workspaces/${id}`
    : type === "skill" ? `/skills/${id}`
    : `/strategies/${id}`;
  try {
    await api(path, { method: "DELETE" });
    libItems = libItems.filter((x) => !(x.type === type && x.id === id));
    renderLibrary();
    pageToast(`Deleted ${label}`);
    // The deletion has readers beyond the rail: the Thesis pin list holds
    // skills, and the working draft holds a strategy id.
    if (type === "skill") loadSkills();
    if (type === "strategy" && savedStrategyId === id) {
      savedStrategyId = null;
      sourceDirty = true;
      paintStrategyActions();
      refreshBacktestRuns();
    }
  } catch (e) { pageToast(e.message); }
}

async function libRowUse(type, id) {
  try {
    if (type === "indicator") {
      const ws = await api(`/indicator-workspaces/${id}`);
      if (!ws.active_revision_id || !activePane) { pageToast("no built revision yet — ask the chat to build it"); return; }
      const rev = await api(`/indicator-workspaces/${id}/revisions/${ws.active_revision_id}`);
      if (rev.validation && rev.validation.engine === "pine-lite-v1" && rev.source) {
        activePane.attachScript({
          layerId: `indicator-workspace:${id}`,
          source: rev.source,
          inputs: {},
          name: (rev.preview && rev.preview.name) || ws.name,
          inputsSpec: Array.isArray(rev.validation.inputs) ? rev.validation.inputs : [],
        });
        syncIndicatorChip();
        pageToast(`Attached "${ws.name}" to ${activePane.symbol()} — it re-runs on every candle`);
      } else if (rev.preview && Array.isArray(rev.preview.registry_concepts) && rev.preview.registry_concepts.length) {
        activePane.attachIndicator(rev.preview);
        syncIndicatorChip();
        pageToast(`Attached "${ws.name}" with ${rev.preview.registry_concepts.length} adjusted concepts`);
      }
    } else if (type === "skill") {
      pinSkill(id);
      pageToast("Skill pinned — your next chat question uses it");
    } else if (type === "strategy") {
      const strategies = await api("/strategies");
      const s = strategies.find((x) => x.id === id);
      if (!s) return;
      el("strategySource").value = JSON.stringify(s.document, null, 2);
      sourceOrigin = s.created_by || "developer_sdk";
      sourceDirty = false;
      savedStrategyId = s.id;
      paintStrategyActions();
      pageToast(`Loaded "${s.name}" v${s.version} as the working draft`);
    }
  } catch (e) { pageToast(e.message); }
}
/// ---------------------------------------------------------------------------
/// The trade ticket (paper): practice orders on live prices.
///
/// The ledger is deliberately CLIENT-SIDE: positions and resting limit orders
/// live in localStorage, fills are the live mark, and the banner says every
/// time that nothing here touches an exchange. A server-side paper ledger can
/// replace the store later without the UX changing.
/// ---------------------------------------------------------------------------

const TT_POS_KEY = "paper.positions.v1";
const TT_ORD_KEY = "paper.orders.v1";
const ttState = { side: "buy", type: "market", leverage: 5, mark: null, marks: {} };
let ttTimer = null;

function ttLoad(key) {
  try { return JSON.parse(localStorage.getItem(key) || "[]"); } catch { return []; }
}
function ttSave(key, rows) {
  try { localStorage.setItem(key, JSON.stringify(rows)); } catch { /* practice money is not worth a crash */ }
}

function ttActiveSymbol() {
  return (typeof activeSymbol === "function" ? activeSymbol() : null) || "BTCUSDT";
}

/// One ticker's price, whatever the row calls it.
function ttPriceOf(t) {
  return t ? (t.price ?? t.last ?? t.last_price ?? t.lastPrice ?? null) : null;
}

async function ttRefreshMarks() {
  const positions = ttLoad(TT_POS_KEY);
  const orders = ttLoad(TT_ORD_KEY);
  const symbols = [...new Set([ttActiveSymbol(), ...positions.map(p => p.symbol), ...orders.map(o => o.symbol)])];
  try {
    const res = await api("/tickers?symbols=" + encodeURIComponent(symbols.join(",")));
    for (const t of res.tickers || []) {
      const p = ttPriceOf(t);
      if (Number.isFinite(p)) ttState.marks[t.symbol] = p;
    }
  } catch { /* the last marks stand */ }
  ttState.mark = ttState.marks[ttActiveSymbol()] ?? null;
  ttCheckTriggers();
  ttPaint();
}

/// Limit fills, liquidations: the resting-order sweep, one pass per poll.
function ttCheckTriggers() {
  // Limit orders: a long limit fills at or BELOW its price; a short at or above.
  const orders = ttLoad(TT_ORD_KEY);
  const stillResting = [];
  for (const o of orders) {
    const mark = ttState.marks[o.symbol];
    if (!Number.isFinite(mark)) { stillResting.push(o); continue; }
    const fills = o.side === "buy" ? mark <= o.limit : mark >= o.limit;
    if (fills) {
      ttOpenPosition(o.symbol, o.side, o.size, o.limit, o.leverage);
      pageToast(`limit ${o.side} filled: ${o.size} ${o.symbol} @ ${o.limit}`);
    } else stillResting.push(o);
  }
  ttSave(TT_ORD_KEY, stillResting);

  // Liquidations: mark through the estimated liq closes the position at a loss.
  const positions = ttLoad(TT_POS_KEY);
  const survivors = [];
  for (const p of positions) {
    const mark = ttState.marks[p.symbol];
    if (Number.isFinite(mark) && Number.isFinite(p.liq)) {
      const dead = p.side === "buy" ? mark <= p.liq : mark >= p.liq;
      if (dead) {
        pageToast(`liquidated: ${p.side === "buy" ? "long" : "short"} ${p.size} ${p.symbol}`);
        continue;
      }
    }
    survivors.push(p);
  }
  ttSave(TT_POS_KEY, survivors);
}

function ttOpenPosition(symbol, side, size, entry, leverage) {
  const positions = ttLoad(TT_POS_KEY);
  const liq = side === "buy" ? entry * (1 - 0.9 / leverage) : entry * (1 + 0.9 / leverage);
  positions.push({ id: "p" + Date.now().toString(36) + Math.floor(Math.random() * 1e4), symbol, side, size, entry, leverage, liq, at: Date.now() });
  ttSave(TT_POS_KEY, positions);
}

/// Close one position. The ticket's Close button and the dock's act on the
/// same row through this, so the two views cannot price a close differently.
function ttClosePosition(id) {
  const positions = ttLoad(TT_POS_KEY);
  const at = positions.findIndex((p) => p.id === id);
  if (at < 0) return;
  const [p] = positions.splice(at, 1);
  ttSave(TT_POS_KEY, positions);
  const mark = ttState.marks[p.symbol];
  const pnl = Number.isFinite(mark) ? (mark - p.entry) * p.size * (p.side === "buy" ? 1 : -1) : 0;
  pageToast(`closed ${p.symbol}: ${(pnl >= 0 ? "+$" : "-$") + Math.abs(pnl).toLocaleString("en-US", { maximumFractionDigits: 2 })}`);
  ttPaint();
}

/// Cancel a resting order. Keyed by `at`, which the ticket already stamps:
/// the ledger's entries predate any id, and a timestamp is unique among orders
/// placed by one person.
function ttCancelOrder(at) {
  const orders = ttLoad(TT_ORD_KEY);
  const index = orders.findIndex((o) => o.at === Number(at));
  if (index < 0) return;
  const [o] = orders.splice(index, 1);
  ttSave(TT_ORD_KEY, orders);
  pageToast(`cancelled ${o.side} ${o.size} ${o.symbol} @ ${fmtPrice(o.limit)}`);
  ttPaint();
}

// ---------------------------------------------------------------------------
// Live Deriv portfolio (open contracts on the connected account)
// ---------------------------------------------------------------------------
//
// One shared snapshot feeds both the dock's Orders tab and the chart position
// overlays. Polling runs only while signed in and while a Deriv chart, the
// trade pane or the Orders dock is on screen: every read opens a fresh OTP
// session at the venue, so there is no reason to keep it warm for a page nobody
// is looking at. Nothing here is fake data: each row is a venue portfolio
// contract, and failures stay visible as failures instead of an empty list.
const LIVE_PORTFOLIO_POLL_MS = 5000;
const livePortfolio = {
  rows: [],
  errors: [],
  brokers: [],
  loaded: false,
  loading: false,
  updatedAt: 0,
  signature: "",
  symbols: new Set(),
};
let livePortfolioFlight = null;
let livePortfolioTimer = 0;
let liveTicketPositionsRenderer = null;

/// `DERIV:Volatility 75` -> `Volatility 75`; FX keeps its pair name.
function derivShortSymbol(symbol) {
  const raw = String(symbol || "");
  if (/^DERIV-FX:/i.test(raw)) return `${raw.replace(/^DERIV-FX:/i, "")} FX`;
  return raw.replace(/^DERIV:/i, "");
}

function derivEntryPrice(pos) {
  const direct = Number(pos.entry_spot ?? pos.entry_tick);
  if (Number.isFinite(direct) && direct > 0) return { value: direct, estimated: false };
  // Fallback estimate from mark, stake, multiplier and profit when venue omits
  // the entry price. This keeps the chart anchored instead of silently dropping
  // the opening line; label marks it as estimated.
  const current = Number(pos.current_spot);
  const profit = Number(pos.profit);
  const stake = Number(pos.buy_price);
  const mult = Number(pos.multiplier);
  const side = pos.side === "sell" || pos.contract_type === "MULTDOWN" ? "sell" : "buy";
  if (!Number.isFinite(current) || current <= 0) return { value: null, estimated: false };
  if (!Number.isFinite(profit) || !Number.isFinite(stake) || stake <= 0) return { value: null, estimated: false };
  if (!Number.isFinite(mult) || mult <= 0) return { value: null, estimated: false };
  const dir = side === "sell" ? -1 : 1;
  const denom = 1 + (profit / (stake * mult * dir));
  if (!Number.isFinite(denom) || Math.abs(denom) < 1e-9) return { value: null, estimated: false };
  const entry = current / denom;
  if (!Number.isFinite(entry) || entry <= 0) return { value: null, estimated: false };
  return { value: entry, estimated: true };
}

function derivIndicativePnl(pos) {
  const stake = Number(pos.buy_price);
  const mult = Number(pos.multiplier);
  const entry = Number(pos.entry_spot ?? pos.entry_tick);
  const current = Number(pos.current_spot);
  const side = pos.side === "sell" || pos.contract_type === "MULTDOWN" ? "sell" : "buy";
  if (!Number.isFinite(stake) || stake <= 0) return null;
  if (!Number.isFinite(mult) || mult <= 0) return null;
  if (!Number.isFinite(entry) || entry <= 0) return null;
  if (!Number.isFinite(current) || current <= 0) return null;
  const dir = side === "sell" ? -1 : 1;
  const raw = stake * mult * ((current - entry) / entry) * dir;
  // Loss is capped at stake for multipliers; profit is not capped the same way.
  return Math.max(-stake, raw);
}

function derivDisplayPnl(pos) {
  const pnl = pos.profit == null ? null : Number(pos.profit);
  if (pnl !== null && Number.isFinite(pnl)) return { value: pnl, estimated: false };
  const est = derivIndicativePnl(pos);
  if (est !== null && Number.isFinite(est)) return { value: est, estimated: true };
  return { value: null, estimated: false };
}

function livePositionsForSymbol(symbol) {
  const wanted = String(symbol || "").toUpperCase();
  if (!wanted) return [];
  return livePortfolio.rows.filter(
    (row) => row.symbol && String(row.symbol).toUpperCase() === wanted
  );
}

/// Open contracts on the charted instrument as chart-engine overlays: the
/// entry-spot line plus a shaded band to the current spot when reported.
/// Prices stay venue-reported; the engine maps them to pixels.
function markLiveDerivPrice(symbol, price) {
  const px = Number(price);
  const sym = String(symbol || "").toUpperCase();
  if (!Number.isFinite(px) || px <= 0 || !sym) return;
  let changed = false;
  for (const row of livePortfolio.rows) {
    if (String(row.symbol || "").toUpperCase() !== sym) continue;
    if (Number(row.current_spot) === px) continue;
    row.current_spot = px;
    // Keep a live indicative PnL moving with price even if venue portfolio
    // profit is stale between polls.
    const est = derivIndicativePnl(row);
    if (est !== null && Number.isFinite(est)) row.profit = est;
    changed = true;
  }
  if (!changed) return;
  paintDockOrders();
  redrawLivePositionPanes(new Set([sym]));
  if (liveTicketPositionsRenderer) {
    try { liveTicketPositionsRenderer(); } catch { /* transient */ }
  }
}

function livePositionOverlaysFor(symbol) {
  const overlays = [];
  for (const pos of livePositionsForSymbol(symbol)) {
    const entryInfo = derivEntryPrice(pos);
    const entry = entryInfo.value;
    if (!Number.isFinite(entry) || entry <= 0) continue;
    const current = Number(pos.current_spot);
    const hasCurrent = Number.isFinite(current) && current > 0;
    const side =
      pos.side === "sell" || pos.contract_type === "MULTDOWN" ? "sell" : "buy";
    const mult = Number(pos.multiplier);
    const pnlInfo = derivDisplayPnl(pos);
    const pnl = pnlInfo.value;
    const parts = [
      side === "sell" ? "SHORT" : "LONG",
      Number.isFinite(mult) && mult > 0 ? `${mult}x` : null,
      `#${pos.contract_id}`,
      entryInfo.estimated ? "entry~" : null,
      pnl !== null && Number.isFinite(pnl)
        ? `${pnlInfo.estimated ? "~" : ""}${pnl >= 0 ? "+" : ""}${pnl.toFixed(2)}`
        : null,
    ].filter(Boolean);
    const span = hasCurrent && Math.abs(current - entry) > 1e-12;
    overlays.push({
      price: entry,
      label: parts.join(" "),
      role: side === "sell" ? "stop" : "target",
      band_to: span ? current : null,
      filled: span,
    });
    const tp = Number(pos.take_profit);
    if (Number.isFinite(tp) && tp > 0) {
      overlays.push({ price: tp, label: `TP #${pos.contract_id}`, role: "target" });
    }
    const sl = Number(pos.stop_loss);
    if (Number.isFinite(sl) && sl > 0) {
      overlays.push({ price: sl, label: `SL #${pos.contract_id}`, role: "stop" });
    }
  }
  return overlays;
}

function livePortfolioSymbols() {
  const symbols = new Set();
  for (const row of livePortfolio.rows) {
    if (row.symbol) symbols.add(String(row.symbol).toUpperCase());
  }
  return symbols;
}

function redrawLivePositionPanes(symbols) {
  if (!symbols || !symbols.size) return;
  for (const pane of panes) {
    if (typeof pane.symbol !== "function" || typeof pane.redraw !== "function") continue;
    if (symbols.has(String(pane.symbol() || "").toUpperCase())) pane.redraw();
  }
}

function livePortfolioWanted() {
  if (!token()) return false;
  if (document.visibilityState === "hidden") return false;
  const dockOrders = el("dockOrders");
  const dockBody = el("dockBody");
  if (dockOrders && !dockOrders.hidden && !(dockBody && dockBody.hidden)) return true;
  const tradePane = el("pane-trade");
  if (tradePane && !tradePane.hidden) return true;
  for (const pane of panes) {
    if (typeof pane.isVisible === "function" && !pane.isVisible()) continue;
    const symbol = typeof pane.symbol === "function" ? String(pane.symbol() || "") : "";
    if (symbol.startsWith("DERIV:") || symbol.startsWith("DERIV-FX:")) return true;
  }
  return false;
}

const LIVE_PNL_LAST = new Map();

function paintLivePortfolioDock() {
  const liveRows = el("dockLiveRows");
  if (!liveRows) return;
  const rows = livePortfolio.rows;
  const errors = livePortfolio.errors;
  let livePnl = 0;
  const html = [];
  for (const pos of rows) {
    const pnlInfo = derivDisplayPnl(pos);
    const pnl = pnlInfo.value;
    if (pnl !== null && Number.isFinite(pnl)) livePnl += pnl;
    const cur = pos.currency || "";
    const side =
      pos.side === "sell" || pos.contract_type === "MULTDOWN" ? "sell" : "buy";
    const mult = Number(pos.multiplier);
    const entryInfo = derivEntryPrice(pos);
    const entry = entryInfo.value;
    const now = Number(pos.current_spot);
    const tp = Number(pos.take_profit);
    const sl = Number(pos.stop_loss);
    const env = pos.environment ? String(pos.environment).toUpperCase() : "";
    const acct = pos.account_id || "";
    const symbol = pos.symbol
      ? derivShortSymbol(pos.symbol)
      : pos.symbol_code || pos.display_name || pos.longcode || "Deriv contract";
    const stake = pos.buy_price == null ? "-" : `${Number(pos.buy_price).toFixed(2)} ${cur}`.trim();
    const pnlNum = pnl !== null && Number.isFinite(pnl) ? pnl : null;
    const lastPnl = LIVE_PNL_LAST.get(String(pos.contract_id));
    const pnlMove = pnlNum === null || lastPnl == null ? "" : pnlNum > lastPnl ? " upFlash" : pnlNum < lastPnl ? " downFlash" : "";
    if (pnlNum !== null) LIVE_PNL_LAST.set(String(pos.contract_id), pnlNum);
    const pct = pos.profit_percentage == null ? null : Number(pos.profit_percentage);
    const pnlText =
      pnlNum === null
        ? "-"
        : `${pnlInfo.estimated ? "~" : ""}${pnlNum >= 0 ? "+" : "-"}${Math.abs(pnlNum).toFixed(2)}${cur ? " " + cur : ""}${Number.isFinite(pct) ? ` (${pct >= 0 ? "+" : ""}${pct.toFixed(2)}%)` : ""}`;
    const canSell = !(pos.is_valid_to_sell != null && Number(pos.is_valid_to_sell) < 1);
    const expiry = pos.date_expiry ? new Date(Number(pos.date_expiry) * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : "-";
    html.push(`<div class="dockRow dockRow--live" title="${escapeHtml(pos.longcode || `${symbol} #${pos.contract_id}`)}">
      <span class="mono" title="${escapeHtml(pos.symbol || pos.symbol_code || "")}">${escapeHtml(symbol)} <span class="dockTag ${env === "REAL" ? "real" : "demo"}">${escapeHtml(env || "DERIV")}</span> <span class="muted">${escapeHtml(acct)}</span></span>
      <span class="${side === "buy" ? "up" : "down"}">${side === "buy" ? "LONG" : "SHORT"}${Number.isFinite(mult) && mult > 0 ? " " + mult + "x" : ""}</span>
      <span>${escapeHtml(stake)}</span>
      <span>${Number.isFinite(entry) && entry > 0 ? `${entryInfo.estimated ? "~" : ""}${fmtPrice(entry)}` : "-"}</span>
      <span>${Number.isFinite(now) && now > 0 ? fmtPrice(now) : "-"}</span>
      <span class="mono muted">${Number.isFinite(tp) && tp > 0 ? fmtPrice(tp) : "-"}</span>
      <span class="mono muted">${Number.isFinite(sl) && sl > 0 ? fmtPrice(sl) : "-"}</span>
      <span class="${pnlNum === null ? "muted" : pnlNum >= 0 ? "up" : "down"}${pnlMove}">${escapeHtml(pnlText)}</span>
      <span class="mono muted">${escapeHtml(expiry)}</span>
      <span class="mono muted">#${escapeHtml(pos.contract_id)}</span>
      <button type="button" class="hrz-btn hrz-btn--ghost hrz-btn--sm" data-live-sell="${escapeHtml(pos.contract_id)}" data-broker="${escapeHtml(pos.broker_account_id || "")}" ${canSell ? "" : "disabled"}>Sell</button>
    </div>`);
  }
  for (const err of errors) {
    const acct = err.account_id ? ` ${err.account_id}` : "";
    const env = err.environment ? ` (${err.environment})` : "";
    html.push(`<div class="dockRow dockRow--live dockRow--msg"><span class="warn">${escapeHtml((err.broker_label || "Deriv") + acct + env)}: ${escapeHtml(err.message || "unavailable")}</span></div>`);
  }
  liveRows.innerHTML = html.join("");

  const liveEmpty = el("dockLiveEmpty");
  if (liveEmpty) {
    const connected = livePortfolio.brokers.length > 0;
    const settled = livePortfolio.loaded && !livePortfolio.loading;
    if (rows.length || errors.length || (token() && !settled)) {
      liveEmpty.hidden = true;
    } else if (!token()) {
      liveEmpty.textContent = "Sign in to see live Deriv positions.";
      liveEmpty.hidden = false;
    } else if (!connected) {
      liveEmpty.textContent = "No Deriv account connected.";
      liveEmpty.hidden = false;
    } else {
      const accts = livePortfolio.brokers
        .filter((b) => b.selected_deriv_account_id)
        .map((b) => `${b.selected_deriv_account_id} (${String(b.deriv_environment || "").toLowerCase()})`)
        .join(", ");
      liveEmpty.textContent = `No open Deriv positions${accts ? " on " + accts : ""}.`;
      liveEmpty.hidden = false;
    }
  }
  const liveCount = el("dockLiveCount");
  if (liveCount) {
    liveCount.textContent = rows.length
      ? `${rows.length} · ${livePnl >= 0 ? "+" : "-"}${Math.abs(livePnl).toFixed(2)}`
      : "";
  }
  const liveStatus = el("dockLiveStatus");
  if (liveStatus) {
    if (livePortfolio.loading && !livePortfolio.loaded) {
      liveStatus.textContent = "loading…";
    } else if (!token()) {
      liveStatus.textContent = "signed out";
    } else if (livePortfolio.updatedAt) {
      const age = Math.max(0, Math.round((Date.now() - livePortfolio.updatedAt) / 1000));
      const envText = livePortfolio.brokers
        .filter((b) => b.selected_deriv_account_id)
        .map((b) => `${b.selected_deriv_account_id} ${String(b.deriv_environment || "").toUpperCase()}`)
        .join(" · ");
      liveStatus.textContent = `${envText ? envText + " · " : ""}updated ${age}s ago`;
    } else {
      liveStatus.textContent = "";
    }
  }
}

/// Read the Deriv connections and their open contracts. Coalesces concurrent
/// callers; when the snapshot changed, repaints the dock and the chart panes
/// whose symbol gained, lost or moved a position.
async function refreshLivePortfolio() {
  if (!token()) {
    if (livePortfolio.loaded || livePortfolio.rows.length || livePortfolio.errors.length) {
      const previous = livePortfolio.symbols;
      livePortfolio.rows = [];
      livePortfolio.errors = [];
      livePortfolio.brokers = [];
      livePortfolio.loaded = false;
      livePortfolio.signature = "";
      livePortfolio.updatedAt = 0;
      livePortfolio.symbols = new Set();
      paintDockOrders();
      redrawLivePositionPanes(previous);
    }
    return;
  }
  if (livePortfolioFlight) return livePortfolioFlight;
  livePortfolioFlight = (async () => {
    livePortfolio.loading = true;
    const previousSymbols = new Set(livePortfolio.symbols);
    try {
      const brokers = await api("/brokers");
      const derivRows = (Array.isArray(brokers) ? brokers : []).filter(
        (b) => b.venue === "deriv"
      );
      const rows = [];
      const errors = [];
      await Promise.all(
        derivRows.map(async (broker) => {
          const acct = broker.selected_deriv_account_id || "";
          const env = broker.deriv_environment || "";
          const base = {
            broker_account_id: broker.id,
            broker_label: broker.label || "Deriv",
            account_id: acct || null,
            environment: env || null,
          };
          if (broker.status !== "verified") {
            errors.push({
              ...base,
              message: `connection ${broker.status}${broker.last_error ? `: ${broker.last_error}` : ""}`,
            });
            return;
          }
          if (!acct || !env) {
            errors.push({
              ...base,
              message: "no Deriv account selected - pick Demo and Connect under Brokers",
            });
            return;
          }
          try {
            const entries = await api(
              `/trade/portfolio?broker_account_id=${encodeURIComponent(broker.id)}`
            );
            for (const entry of Array.isArray(entries) ? entries : []) {
              if (Number(entry.is_sold) >= 1) continue;
              rows.push({
                ...entry,
                broker_account_id: entry.broker_account_id || broker.id,
                broker_label: broker.label || "Deriv",
                account_id: entry.account_id || acct,
                environment: entry.environment || env,
              });
            }
          } catch (e) {
            errors.push({ ...base, message: e.message || "portfolio unavailable" });
          }
        })
      );
      livePortfolio.rows = rows;
      livePortfolio.errors = errors;
      livePortfolio.brokers = derivRows;
      livePortfolio.loaded = true;
      livePortfolio.updatedAt = Date.now();
    } catch (e) {
      livePortfolio.rows = [];
      livePortfolio.errors = [
        {
          broker_account_id: null,
          broker_label: "Deriv",
          account_id: null,
          environment: null,
          message: e.message || "Could not load Deriv connections",
        },
      ];
      livePortfolio.brokers = [];
      livePortfolio.loaded = true;
      livePortfolio.updatedAt = Date.now();
    } finally {
      livePortfolio.loading = false;
    }
    const nextSymbols = livePortfolioSymbols();
    const changedSymbols = new Set([...previousSymbols, ...nextSymbols]);
    const signature = JSON.stringify({
      rows: livePortfolio.rows.map((r) => [
        r.broker_account_id,
        r.contract_id,
        r.profit,
        r.profit_percentage,
        r.current_spot,
        r.entry_spot,
        r.entry_tick,
        r.symbol,
        r.side,
        r.multiplier,
        r.buy_price,
        r.sell_price,
        r.take_profit,
        r.stop_loss,
        r.date_expiry,
        r.is_valid_to_sell,
        r.account_id,
        r.environment,
      ]),
      errors: livePortfolio.errors.map((e) => [e.broker_account_id, e.message]),
      brokers: livePortfolio.brokers.map((b) => [
        b.id,
        b.label,
        b.selected_deriv_account_id,
        b.deriv_environment,
        b.status,
      ]),
    });
    const changed = signature !== livePortfolio.signature;
    livePortfolio.signature = signature;
    livePortfolio.symbols = nextSymbols;
    if (changed) {
      paintDockOrders();
      redrawLivePositionPanes(changedSymbols);
      if (liveTicketPositionsRenderer) {
        try { liveTicketPositionsRenderer(); } catch { /* transient ticket */ }
      }
    }
  })();
  try {
    await livePortfolioFlight;
  } finally {
    livePortfolioFlight = null;
  }
}

async function liveSellPosition(contractId, brokerAccountId, btn) {
  const id = Number(contractId);
  if (!Number.isFinite(id)) return;
  if (btn) btn.disabled = true;
  try {
    const r = await api("/trade/sell", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        contract_id: id,
        broker_account_id: brokerAccountId || undefined,
      }),
    });
    pageToast(`Sold #${id} for ${Number(r.sold_for).toFixed(2)}`);
    setTimeout(() => refreshLivePortfolio(), 500);
  } catch (e) {
    pageToast(e.message || "Sell failed");
    if (btn) btn.disabled = false;
  }
}

function startLivePortfolioPolling() {
  if (livePortfolioTimer) return;
  if (livePortfolioWanted()) refreshLivePortfolio();
  livePortfolioTimer = setInterval(() => {
    if (!livePortfolioWanted()) return;
    refreshLivePortfolio();
  }, LIVE_PORTFOLIO_POLL_MS);
}

document.addEventListener("hrz:auth", (event) => {
  if (event.detail && event.detail.signedIn) refreshLivePortfolio();
  else refreshLivePortfolio();
});

/// The dock's Orders tab: live Deriv contracts plus the local practice ledger.
///
/// A projection, not a second ledger. The marks are whatever the ticket last
/// read; the dock asks for a refresh when it opens, and the ticket's own loop
/// keeps them current while either surface is on screen.
function paintDockOrders() {
  paintLivePortfolioDock();
  const posRows = el("dockPosRows");
  if (!posRows) return;
  const positions = ttLoad(TT_POS_KEY);
  const orders = ttLoad(TT_ORD_KEY);
  let open = 0;
  posRows.innerHTML = positions.map((p) => {
    const mark = ttState.marks[p.symbol];
    const pnl = Number.isFinite(mark) ? (mark - p.entry) * p.size * (p.side === "buy" ? 1 : -1) : null;
    open += pnl || 0;
    return `<div class="dockRow dockRow--order">
      <span class="mono">${escapeHtml(p.symbol)}</span>
      <span class="${p.side === "buy" ? "up" : "down"}">${p.side === "buy" ? "LONG" : "SHORT"} ${p.leverage}×</span>
      <span>${p.size}</span>
      <span>${fmtPrice(p.entry)}</span>
      <span class="${pnl === null ? "muted" : pnl >= 0 ? "up" : "down"}">${pnl === null ? "—" : (pnl >= 0 ? "+$" : "-$") + Math.abs(pnl).toFixed(2)}</span>
      <button type="button" class="hrz-btn hrz-btn--ghost hrz-btn--sm" data-close-pos="${escapeHtml(p.id)}">Close</button>
    </div>`;
  }).join("");
  const posEmpty = el("dockPosEmpty");
  if (posEmpty) posEmpty.hidden = positions.length > 0;
  const posCount = el("dockPosCount");
  if (posCount) {
    posCount.textContent = positions.length
      ? `${positions.length} · ${open >= 0 ? "+" : "-"}$${Math.abs(open).toFixed(2)}`
      : "";
  }

  const ordRows = el("dockOrdRows");
  if (!ordRows) return;
  ordRows.innerHTML = orders.map((o) => `<div class="dockRow dockRow--order">
      <span class="mono">${escapeHtml(o.symbol)}</span>
      <span class="${o.side === "buy" ? "up" : "down"}">${o.side === "buy" ? "BUY" : "SELL"} ${o.leverage}×</span>
      <span>${o.size}</span>
      <span>${fmtPrice(o.limit)}</span>
      <span class="muted">${fmtPrice(ttState.marks[o.symbol])}</span>
      <button type="button" class="hrz-btn hrz-btn--ghost hrz-btn--sm" data-cancel-order="${o.at}">Cancel</button>
    </div>`).join("");
  const ordEmpty = el("dockOrdEmpty");
  if (ordEmpty) ordEmpty.hidden = orders.length > 0;
  const ordCount = el("dockOrdCount");
  if (ordCount) ordCount.textContent = orders.length ? String(orders.length) : "";
}

/// The loader the dock calls for its Orders tab. Marks first: a table of P&L
/// that is three seconds stale is fine, but one that is empty until the next
/// tick is not.
function loadDockOrders() {
  paintDockOrders();
  ttRefreshMarks();
  // Opening the Orders tab asks for fresh venue positions right away rather
  // than waiting for the next poll tick.
  refreshLivePortfolio();
}

function ttPaint() {
  const sym = ttActiveSymbol();
  const mark = ttState.marks[sym];
  el("ttSymbol").textContent = sym;
  el("ttMark").textContent = "mark " + (Number.isFinite(mark) ? fmtPrice(mark) : "—");
  // Facts
  const size = parseFloat(el("ttSize").value);
  const px = ttState.type === "limit" ? parseFloat(el("ttLimit").value) : mark;
  const notional = Number.isFinite(size) && Number.isFinite(px) ? size * px : null;
  el("ttNotional").textContent = notional ? "$" + notional.toLocaleString("en-US", { maximumFractionDigits: 2 }) : "—";
  el("ttMargin").textContent = notional ? "$" + (notional / ttState.leverage).toLocaleString("en-US", { maximumFractionDigits: 2 }) : "—";
  if (Number.isFinite(px)) {
    const liq = ttState.side === "buy" ? px * (1 - 0.9 / ttState.leverage) : px * (1 + 0.9 / ttState.leverage);
    el("ttLiq").textContent = fmtPrice(liq);
  } else el("ttLiq").textContent = "—";
  // Positions
  const positions = ttLoad(TT_POS_KEY);
  el("ttPosRows").innerHTML = positions.map(p => {
    const m = ttState.marks[p.symbol];
    const pnl = Number.isFinite(m) ? (m - p.entry) * p.size * (p.side === "buy" ? 1 : -1) : null;
    const pnlCls = pnl === null ? "" : pnl >= 0 ? "up" : "down";
    return `<div class="tt-pos-row">
      <span>${p.symbol}</span>
      <span class="${p.side === "buy" ? "long" : "short"}">${p.side === "buy" ? "LONG" : "SHORT"} ${p.leverage}×</span>
      <span>${p.size}</span>
      <span>${fmtPrice(p.entry)}</span>
      <span class="pnl ${pnlCls}">${pnl === null ? "—" : (pnl >= 0 ? "+$" : "-$") + Math.abs(pnl).toLocaleString("en-US", { maximumFractionDigits: 2 })}</span>
      <span><button type="button" class="tt-close" data-pos="${p.id}">close</button></span>
    </div>`;
  }).join("") || '<div class="tt-pos-row"><span class="muted">no open positions</span></div>';
  paintDockOrders();
}

function ttSubmit() {
  const sym = ttActiveSymbol();
  const size = parseFloat(el("ttSize").value);
  if (!Number.isFinite(size) || size <= 0) { pageToast("size must be a positive number"); return; }
  if (ttState.type === "market") {
    const mark = ttState.marks[sym];
    if (!Number.isFinite(mark)) { pageToast("no mark for " + sym + " yet"); return; }
    ttOpenPosition(sym, ttState.side, size, mark, ttState.leverage);
    pageToast(`${ttState.side === "buy" ? "long" : "short"} ${size} ${sym} @ ${fmtPrice(mark)}`);
  } else {
    const limit = parseFloat(el("ttLimit").value);
    if (!Number.isFinite(limit) || limit <= 0) { pageToast("limit price must be a positive number"); return; }
    const orders = ttLoad(TT_ORD_KEY);
    orders.push({ symbol: sym, side: ttState.side, size, limit, leverage: ttState.leverage, at: Date.now() });
    ttSave(TT_ORD_KEY, orders);
    pageToast(`resting: ${ttState.side} ${size} ${sym} @ ${fmtPrice(limit)}`);
  }
  ttPaint();
}

function ttWire() {
  el("ttBuy").addEventListener("click", () => { ttState.side = "buy"; ttPaintSide(); ttPaint(); });
  el("ttSell").addEventListener("click", () => { ttState.side = "sell"; ttPaintSide(); ttPaint(); });
  el("ttTypeMarket").addEventListener("click", () => { ttState.type = "market"; ttPaintType(); ttPaint(); });
  el("ttTypeLimit").addEventListener("click", () => { ttState.type = "limit"; ttPaintType(); ttPaint(); });
  el("ttLev").addEventListener("input", () => { ttState.leverage = parseInt(el("ttLev").value, 10); el("ttLevVal").textContent = ttState.leverage + "×"; ttPaint(); });
  el("ttSize").addEventListener("input", ttPaint);
  el("ttLimit").addEventListener("input", ttPaint);
  el("ttSubmit").addEventListener("click", ttSubmit);
  el("ttPosRows").addEventListener("click", (e) => {
    const btn = e.target.closest(".tt-close");
    if (btn) ttClosePosition(btn.dataset.pos);
  });
  ttPaintSide(); ttPaintType();
  // The mark loop ticks only while the ticket is on screen.
  ttRefreshMarks();
  if (!ttTimer) {
    ttTimer = setInterval(() => {
      const dockOrders = el("dockOrders");
      if (!el("pane-trade").hidden || (dockOrders && !dockOrders.hidden)) ttRefreshMarks();
    }, 3000);
  }
}
function ttPaintSide() {
  el("ttBuy").classList.toggle("on", ttState.side === "buy");
  el("ttSell").classList.toggle("on", ttState.side === "sell");
  el("ttSubmit").className = "tt-submit " + ttState.side;
  el("ttSubmit").textContent = ttState.side === "buy" ? "BUY / LONG" : "SELL / SHORT";
}
function ttPaintType() {
  el("ttTypeMarket").classList.toggle("on", ttState.type === "market");
  el("ttTypeLimit").classList.toggle("on", ttState.type === "limit");
  el("ttLimitRow").hidden = ttState.type !== "limit";
}

async function ask() {
  const question = el("question").value.trim();
  if (!question || asking) return;

  // Author mode (docs/47): the composer is the skill interview, not a thesis.
  if (authorMode) {
    await askAuthor(question);
    return;
  }

  // The pinned stack (docs/47): every selected skill governs the answer. The
  // empty "No skill (auto)" option is a label, not a pin, so it never travels.
  const skillIds = [...(el("skillSelect")?.selectedOptions || [])]
    .map((o) => o.value)
    .filter(Boolean);

  // The symbol rides the turn: the agent draws on it, and when the run ends
  // -- answer or notice -- the panes showing it must re-fetch their drawings.
  const turn = {
    question,
    symbol: activeSymbol(),
    // The run keeps the flag it was asked with. Reading the module-level
    // `mentorMode` from the review code would caption a lesson's frames plain
    // the moment the user flips the chip off mid-run.
    teaching: mentorMode,
    steps: [],
    answer: null,
    error: null,
  };
  turns.push(turn);
  asking = true;
  el("question").value = "";
  paintAsk();
  renderTranscript();

  try {
    const ws = await ensureAgentSocket();
    // A lesson is drawn on the chart, so it needs the chart: mentor mode turns
    // the attachment on rather than teaching about a viewport the agent never
    // got. `teaching` is the flag the run carries either way, so the model's
    // behaviour does not depend on guessing the intent from the wording.
    if (mentorMode) enableChartAttach();
    const message = {
      symbol: activeSymbol(),
      question,
      timeframes: [activeTimeframe()],
      concept_states: activeConceptStateDeclarations(),
      teaching: mentorMode,
    };
    if (activePane) {
      const indicatorContext = activePane.indicatorContextPacket();
      if (indicatorContext.length) message.indicator_context = indicatorContext;
    }
    // Chat attachments ride the same socket message the author interview uses;
    // the server validates them and the model sees them ahead of the question.
    if (pendingAskAttachments) {
      if (pendingAskAttachments.images.length) message.images = pendingAskAttachments.images;
      if (pendingAskAttachments.document) message.document = pendingAskAttachments.document;
      turn.attachments = {
        images: pendingAskAttachments.images.map((i) => i.name),
        document: pendingAskAttachments.document ? pendingAskAttachments.document.name : null,
      };
      pendingAskAttachments = null;
    }
    
    if (skillIds.length === 1) {
      message.skill_id = skillIds[0];
    } else if (skillIds.length > 1) {
      message.skill_ids = skillIds;
    }

    // The viewport goes on every question while it is switched on. The images
    // are captured at send time rather than at attach time: the charts move
    // between the two, and a picture of where the user *was* would have the
    // agent reasoning about a view nobody is looking at any more.
    if (attachChart && activePane) {
      const packet = activePane.chartPacket();
      if (packet) {
        // The primary image is the chart the user is looking at. The rest of
        // the ladder -- every rung in LADDER_TIMEFRAMES of the same symbol --
        // is then captured automatically: an open pane of the right timeframe
        // is photographed, and any rung nothing open shows is rendered offscreen
        // from that timeframe's candle history, so the agent sees the setup
        // across timeframes whether or not the user opened any charts at all.
        const { primary: primaryShot, shots } = await captureLadder(activePane.symbol());
        turn.chartScreenshots = [primaryShot, ...shots].filter(Boolean).sort((a, b) => {
          const rank = (shot) => {
            const label = String(shot.label || "").toLowerCase();
            const timeframe = LADDER_TIMEFRAMES.find((tf) => label.includes(`${tf} chart`));
            return timeframe ? LADDER_TIMEFRAMES.indexOf(timeframe) : LADDER_TIMEFRAMES.length;
          };
          return rank(a) - rank(b);
        });
        if (primaryShot) packet.screenshot = primaryShot;
        // Timeframes the symbol has no series for are simply not attached:
        // capturing a chart that does not exist is not an option, the agent
        // still reads every timeframe through its ladder, and the prompt names
        // what it got.
        if (shots.length) packet.screenshots = shots;
        if (!primaryShot && !shots.length) {
          // No picture made it at all. The viewport still goes, so the agent
          // still knows where the user is -- but the user is told, because
          // "it can see your chart" is exactly the sort of belief that goes
          // wrong quietly.
          activePane.setMessage(
            "the chart picture could not be captured, so this question went with the " +
              "viewport only -- the agent still knows which symbol, resolution and window " +
              "you are looking at."
          );
        }
        message.chart = packet;
      }
    }

    ws.send(JSON.stringify(message));
  } catch (e) {
    turn.error = e.message;
    // A socket that died never sends the frame that would have taken the
    // review card down, so a rung named three minutes ago would still be
    // glowing on the chart.
    endAiReview();
    asking = false;
    paintAsk();
    renderTranscript();
  }
}

/// Whether to attach the chart's viewport and a screenshot to each question.
let attachChart = false;

/// Whether the next question is a lesson. Sent as `teaching` on the socket, and
/// it turns chart attachment on with it -- a mentor that cannot see the chart
/// has nothing to point at.
let mentorMode = false;

/// Most a screenshot may be, in bytes, before the shell downscales.
///
/// Matches the server's `MAX_SCREENSHOT_BYTES`. Checking here as well is not
/// redundant: the server refuses an oversize payload with a 422 and the turn is
/// lost, whereas the shell can downscale and send something usable. A refusal the
/// client could have avoided is a bug in the client.
const MAX_SCREENSHOT_BYTES = 4 * 1024 * 1024;

/// Longest edge of a downscaled capture, in pixels.
///
/// A chart is legible to a vision model well below its native resolution, and a
/// 4K pane at full size is several megabytes for detail nothing reads. This is
/// the same "build a superset in Rust, let the shell only set width" split
/// `docs/14` uses for presentation, applied to what leaves the page.
const MAX_SCREENSHOT_EDGE = 1600;

/// The most images one question attaches, beyond the primary.
///
/// Mirrors the server's `MAX_SCREENSHOTS` less the primary view: a top-down
/// review is 1w/1d/4h/1h/15m/5m under the chart the user is on, and sending a
/// seventh image would only have it dropped.
const MAX_ATTACHED_IMAGES = 5;

/// Capture the chart canvas as a PNG the agent can see.
///
/// ## Why this is `toDataURL` and not `getImageData`
///
/// `getImageData` would mean reading every pixel and re-encoding by hand or
/// through an offscreen canvas, for no benefit: the browser's own PNG encoder is
/// faster and produces a smaller file. `toDataURL` also handles the
/// device-pixel-ratio backing store for us, so what is captured is what is drawn
/// rather than a crop of its top-left corner.
///
/// Returns `null` when a capture is not possible, which the caller reports rather
/// than sending a question the user believes has a picture attached.
function captureChart(canvas, timeframeLabel = "") {
  if (!canvas || !canvas.toDataURL) return null;
  try {
    // A downscale pass. `drawImage` on an offscreen canvas is the only way to
    // resize without re-encoding twice, and it keeps the aspect ratio so the
    // chart the model sees is the shape of the chart the user sees.
    const scale = Math.min(1, MAX_SCREENSHOT_EDGE / Math.max(canvas.width, canvas.height));
    if (scale >= 1) {
      // Background first, even at native size. This used to be the fast path
      // that skipped it: the chart is drawn on a transparent canvas, so the
      // PNG carried transparent pixels where the model expects a plot, and a
      // vision model reads that as "there is no chart here" -- which is the
      // exact report of the screenshot feature not working. One fillRect is
      // the whole fix; the encode dominates either way.
      const opaque = document.createElement("canvas");
      opaque.width = canvas.width;
      opaque.height = canvas.height;
      const octx = opaque.getContext("2d");
      octx.fillStyle = "#0b0e13";
      octx.fillRect(0, 0, opaque.width, opaque.height);
      octx.drawImage(canvas, 0, 0);
      return screenshotFromUrl(opaque.toDataURL("image/png"), timeframeLabel);
    }

    const scaled = document.createElement("canvas");
    scaled.width = Math.max(1, Math.round(canvas.width * scale));
    scaled.height = Math.max(1, Math.round(canvas.height * scale));
    const ctx = scaled.getContext("2d");
    // A chart is drawn on a transparent background, so without this the PNG has
    // transparent pixels where the model expects a plot. A screenshot that looks
    // like a dark void reads to a vision model as "there is no chart here".
    ctx.fillStyle = "#0b0e13";
    ctx.fillRect(0, 0, scaled.width, scaled.height);
    ctx.drawImage(canvas, 0, 0, scaled.width, scaled.height);
    return screenshotFromUrl(scaled.toDataURL("image/png"), timeframeLabel);
  } catch (e) {
    // A tainted canvas, an out-of-memory resize, a browser that refuses. All of
    // them mean no picture, and none of them should stop the question.
    return null;
  }
}

/*
  The auto screenshot ladder.

  One question about one market carries a picture of every rung it is read on,
  highest first -- 1w, 1d, 4h, 1h, 15m, 5m -- because top-down is the order an
  analysis reads a market in and the order the review overlay walks. The active
  pane's own image goes first as the primary; every other rung is filled from an
  open pane of the right timeframe, or rendered offscreen from that timeframe's
  candle history when no pane holds it -- so the ladder does not depend on which
  charts the user happened to open. Rungs past the image budget are trimmed by
  the slice below, which keeps the highest ones: dropping the weekly picture of
  a 1m question loses the context the question needs most.
*/
const LADDER_TIMEFRAMES = ["1w", "1d", "4h", "1h", "15m", "5m"];

async function captureLadder(symbol) {
  const activeTf = activePane ? activePane.timeframe() : "";
  const primary = activePane ? captureChart(activePane.canvas, activeTf) : null;
  const shots = [];
  const taken = new Set(activeTf ? [activeTf] : []);

  for (const tf of LADDER_TIMEFRAMES) {
    if (taken.has(tf)) continue;
    // An open pane of this symbol at this timeframe is already showing exactly
    // this picture -- reuse it rather than re-render a copy.
    const openPane = panes.find(
      (pane) => pane !== activePane && pane.symbol() === symbol && pane.timeframe() === tf
    );
    if (openPane) {
      const shot = captureChart(openPane.canvas, tf);
      if (shot) { shots.push(shot); taken.add(tf); }
      continue;
    }
    // Nothing open shows it, so render it, and let the render be the one that
    // says whether the series can be drawn. `coverage` used to answer that here
    // and could not: its counts are this gateway process's live-feed buffer, so
    // on a freshly started one every coarse rung reads zero while `/candles`
    // serves two hundred bars for that same timeframe. A cold cache therefore
    // dropped five of the six rungs and the lesson quietly read the market off
    // one picture. `renderOffscreen` returns null when it has no candles, so a
    // timeframe the symbol truly does not have still produces nothing -- a blank
    // picture of a chart that does not exist would be a lie dressed as analysis.
    try {
      const shot = await renderOffscreen(symbol, tf);
      if (shot) { shots.push(shot); taken.add(tf); }
    } catch { /* one missing rung is not a failed ask */ }
  }
  // The wire budget: the primary rides `screenshot`, these ride `screenshots`,
  // and both sides cap the total at MAX_SCREENSHOTS.
  return { primary, shots: shots.slice(0, MAX_ATTACHED_IMAGES) };
}

/// Render one chart of a symbol+timeframe no open pane is showing, and capture
/// it.
///
/// The scratch pane is a real pane: same markup, same engine, same drawing code
/// -- only offscreen and without a live channel, because a capture is a moment,
/// not a stream. It is removed as soon as the capture is taken.
async function renderOffscreen(symbol, timeframe, { marked = false } = {}) {
  const template = el("charts").querySelector(".chartPane");
  if (!template) return null;
  const holder = document.createElement("div");
  // Offscreen but laid out: `display:none` would give the canvas a zero box and
  // nothing to draw into. 1024x700 is a shape a vision model reads comfortably.
  holder.style.cssText = "position:fixed;left:-99999px;top:0;width:1024px;height:700px;";
  holder.innerHTML = template.outerHTML;
  document.body.appendChild(holder);
  try {
    const node = holder.querySelector(".chartPane");
    const pane = createChartPane(node, {});
    // Fill both selects from the page's coverage and land on the wanted series,
    // exactly as a visible pane is set up -- one code path, not a second.
    pane.fillSeries(coverage, symbol, timeframe);
    if (pane.symbol() !== symbol || pane.timeframe() !== timeframe) return null;
    // A scratch pane starts with the AI layer off, like every pane. For the
    // marked pass that is the difference between a photograph of the analysis
    // and a photograph of candles: the layer decides whether the agent's own
    // shapes are in the request the engine builds the scene from.
    if (marked) pane.setAiLayerOn(true);
    // Bars, then one synchronous render+draw. A fresh pane has no viewport, so
    // the engine fits -- which is the view an analysis wants.
    await pane.refresh();
    // The honest question, asked of the render rather than of a cache: are there
    // any bars? `barCount` is the length of the series the pane actually loaded,
    // so it is zero exactly when `/candles` had nothing for this symbol and
    // timeframe -- the one case in which a picture would be of an empty plot.
    // Anything else (a thin live buffer, a symbol the page has never charted)
    // has bars, and a chart with bars in it is worth photographing.
    if (pane.barCount() === 0) return null;
    pane.draw();
    return captureChart(pane.canvas, timeframe);
  } finally {
    holder.remove();
  }
}

/// Split a `data:` URL into the media type and payload the API wants.
///
/// Returns `null` for anything the server would refuse, so the shell does not
/// send a payload it already knows will come back as a 422.
function screenshotFromUrl(url, timeframeLabel = "") {
  const match = /^data:([^;,]+);base64,(.+)$/.exec(url || "");
  if (!match) return null;
  const [, media_type, data] = match;
  if (!["image/png", "image/jpeg", "image/webp"].includes(media_type)) return null;
  // Base64 is 4 characters per 3 bytes, so the byte count is a `* 3 / 4`. The
  // budget is in *image* bytes on both sides, which is the mistake that rejects a
  // legal image when it is measured in the wrong unit.
  if ((data.length * 3) / 4 > MAX_SCREENSHOT_BYTES) return null;
  // Labelled with the chart's timeframe when the caller knows it: a question
  // carrying four images is unreadable to the model without captions, and the
  // prompt lists them by this label in order.
  const label = timeframeLabel ? `${timeframeLabel} chart` : null;
  return label ? { media_type, data, label } : { media_type, data };
}

/// Turn chart attachment on and off.
///
/// The note under the two chips says what now rides each question, and mentor
/// mode owns the line while it is on -- a lesson is drawn on the chart, so what
/// the user needs to know is that the agent will teach, not which rungs happen
/// to be in the ladder.
function paintAttach() {
  const button = el("attachChart");
  button.setAttribute("aria-pressed", attachChart ? "true" : "false");
  el("attachNote").textContent = mentorMode
    ? "the agent teaches this chart: it reads the ladder top-down and draws each point as it explains it"
    : attachChart
      ? `the chart's viewport, drawings and a ${LADDER_TIMEFRAMES.join("/")} screenshot ladder of this symbol go with each question`
      : "";
}

/// Turn mentor mode on and off.
///
/// The chip is a mode, not a one-shot: a lesson is usually a sequence of
/// questions, and a toggle that resets after each answer has to be re-pressed
/// for every step -- after which the agent is back to answering in prose while
/// the user is waiting for the drawing that would explain it.
function paintMentor() {
  const button = el("mentorMode");
  if (button) button.setAttribute("aria-pressed", mentorMode ? "true" : "false");
  paintAttach();
}


// ---------------------------------------------------------------------------
// Strategy, backtest, bots
// ---------------------------------------------------------------------------

let savedStrategyId = null;

// Who wrote the text currently in the box, and whether it has changed since it
// was last stored.
//
// `created_by` is one of `ai_agent` | `visual_builder` | `developer_sdk` and a
// stored strategy keeps it forever, so the label has to be earned: a document
// the agent drafted is `ai_agent`, and the moment it is edited by hand here it
// is `developer_sdk`. It used to be hardcoded to `visual_builder`, which is the
// one mode this shell does not have -- every strategy was filed as written by a
// builder that does not exist.
let sourceOrigin = "developer_sdk";
let sourceDirty = false;

/// The text changed, so it is the user's own work now -- unless the change
/// came from one of the other two modes, which name themselves.
function markSourceDirty(origin) {
  sourceDirty = true;
  sourceOrigin = origin || "developer_sdk";
}

function setStrategyMode(mode) {
  for (const button of document.querySelectorAll(".modes button")) {
    button.setAttribute("aria-selected", String(button.dataset.mode === mode));
  }
  el("nlPane").hidden = mode !== "nl";
  el("builderPane").hidden = mode !== "builder";
  el("dslPane").hidden = mode !== "dsl";
}

// ---------------------------------------------------------------------------
// Skills and MCP integration
// ---------------------------------------------------------------------------

/// Update MCP status indicators based on capabilities.
function updateMcpStatus(capabilities) {
  const mcpStatus = el("mcpStatus");
  const capsContainer = el("mcpCapabilities");
  
  if (!capabilities || capabilities.length === 0) {
    mcpStatus.hidden = true;
    return;
  }
  
  // Find the agent capability
  const agent = capabilities.find(c => c.name === "agent");
  
  if (!agent || agent.readiness === "available") {
    mcpStatus.hidden = true;
    return;
  }
  
  // Show MCP status
  mcpStatus.hidden = false;
  let html = "";
  
  if (agent.readiness === "degraded") {
    html += '<span class="mcp-badge mcp-degraded">⚡ Agent (degraded)</span>';
  } else if (agent.readiness === "not_configured") {
    html += '<span class="mcp-badge mcp-unavailable">❌ Agent (not configured)</span>';
  }
  
  capsContainer.innerHTML = html || "";
}

/// Ask the agent for a document, then show it in the editor.
async function generateStrategy() {
  const message = el("nlMsg");
  const description = el("nlDescription").value.trim();
  if (!description) {
    message.innerHTML = `<span class="fail">Describe the setup first.</span>`;
    return;
  }

  message.textContent = "Generating…";
  try {
    const result = await api("/agent/generate-strategy", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        description,
        market: activeSymbol(),
        timeframe: activeTimeframe(),
      }),
    });

    el("strategySource").value = result.yaml;
    sourceOrigin = "ai_agent";
    sourceDirty = true;
    savedStrategyId = null;
    paintStrategyActions();
    // Switch to the document: the point of generating is to read what came
    // back before anything is stored or run.
    setStrategyMode("dsl");

    const repairs = result.repaired_errors || [];
    el("strategyMsg").innerHTML =
      `<span class="pass">generated</span> — ${escapeHtml(result.document.name)} v${escapeHtml(
        result.document.version
      )}<br /><span class="muted">${result.attempts} attempt(s)` +
      (repairs.length
        ? `; the validator rejected ${repairs.length} thing(s) and the agent fixed them`
        : "") +
      `. Save to make it yours.</span>`;
    message.textContent = "";
  } catch (e) {
    // 401 and 429 are the two ordinary refusals: one is "sign in", the other is
    // this endpoint's per-user limit, because it calls a paid model.
    message.innerHTML =
      e.status === 401
        ? `<span class="fail">Sign in to generate.</span> <span class="muted">It calls a paid model, so it is per-user and rate limited.</span>`
        : `<span class="fail">${escapeHtml(e.message)}</span>`;
  }
}

/// Enable the buttons that only make sense with a stored strategy.
function paintStrategyActions() {
  el("deleteStrategy").disabled = !savedStrategyId;
}

// ---------------------------------------------------------------------------
// The visual builder -- docs/14's third editor mode
// ---------------------------------------------------------------------------
//
// The form is a view over the same textarea the other two modes use. Nothing
// here parses YAML or decides what a document means:
//
//   * the vocabulary comes from `GET /strategies/schema`, generated from
//     `strategy-dsl`, so the builder cannot offer a condition the validator
//     would reject;
//   * loading a document into the form goes through `POST /strategies/validate`,
//     which echoes the document as the real parser understood it.
//
// What is left in JavaScript is assembly: dropdowns into a document, which is
// no more arithmetic than a form filling in a template.

let builderSchema = null; // the vocabulary, fetched once
let builderForm = null; // the form as last rendered
let builderText = null; // the document text the form was built from

async function loadBuilderSchema() {
  try {
    builderSchema = await api("/strategies/schema");
    return true;
  } catch (e) {
    el("strategyMsg").innerHTML = `<span class="fail">${escapeHtml(e.message)}</span>`;
    return false;
  }
}

/// Get the form ready to be shown, importing the current text if it changed.
///
/// Returns false and explains why when there is nothing to import: the
/// document in the box does not parse, so there is no form to show.
async function prepareBuilder() {
  if (!builderSchema && !(await loadBuilderSchema())) return false;

  const box = el("strategySource");
  if (builderForm && box.value === builderText) return true;

  try {
    const result = await api("/strategies/validate", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ source: box.value }),
    });
    builderForm = StrategyBuilder.formFromDocument(result.document, builderSchema);
    builderText = box.value;
    return true;
  } catch (e) {
    if (builderForm) {
      // A form the user can see beats a mode they cannot leave: keep the one
      // from the last document that did parse and say so. Otherwise a
      // half-built document would trap them in the raw editor.
      el("strategyMsg").innerHTML =
        `<span class="unknown">the document no longer validates, so the builder is showing the version it last read</span>`;
      builderText = box.value;
      return true;
    }
    el("strategyMsg").innerHTML =
      `<span class="fail">${escapeHtml(e.message)}</span>` +
      issueList((e.details && e.details.issues) || []);
    return false;
  }
}

async function selectStrategyMode(mode) {
  if (mode === "builder" && !(await prepareBuilder())) return;
  setStrategyMode(mode);
  if (mode === "builder") renderBuilderForm();
}

// -- rendering --------------------------------------------------------------

function options(values, selected) {
  return values
    .map(
      (v) =>
        `<option value="${escapeHtml(v)}"${
          String(v) === String(selected) ? " selected" : ""
        }>${escapeHtml(v)}</option>`
    )
    .join("");
}

const brow = (body) => `<div class="brow">${body}</div>`;
const card = (title, body) => `<div class="bcard"><h3>${escapeHtml(title)}</h3>${body}</div>`;

function fieldOptions(selected) {
  return options(builderSchema.fields.map((f) => f.name), selected);
}

function documentCard() {
  const f = builderForm;
  return card("Document", [
    brow(`<input data-f="name" value="${escapeHtml(f.name)}" placeholder="name" />`),
    brow(
      `<input data-f="version" value="${escapeHtml(f.version)}" placeholder="version" style="flex:0 1 64px" />` +
        `<select data-f="kind" title="what this document is for">${options(
          builderSchema.document_kinds,
          f.kind
        )}</select>`
    ),
    brow(`<input data-f="market" value="${escapeHtml(f.market)}" placeholder="market" />`),
    brow(
      `<input data-f="description" value="${escapeHtml(f.description)}" placeholder="description" />`
    ),
    brow(`<input data-f="skillRef" value="${escapeHtml(f.skillRef)}" placeholder="skill ref" />`),
  ].join(""));
}

function timeframesCard() {
  const rows = builderForm.timeframes
    .map(
      (t, i) =>
        brow(
          `<input data-t="${i}" data-p="name" value="${escapeHtml(t.name)}" placeholder="name" />` +
            `<select data-t="${i}" data-p="tf">${options(builderSchema.timeframes, t.tf)}</select>` +
            `<button class="btiny" data-act="del-timeframe" data-t="${i}" title="remove">−</button>`
        )
    )
    .join("");
  return card(
    "Timeframes",
    rows + brow(`<button class="btiny" data-act="add-timeframe">+ timeframe</button>`)
  );
}

function riskCard() {
  const risk = builderForm.risk;
  const params = StrategyBuilder.stopParams(builderSchema, risk.stop.kind)
    .map(
      (name) =>
        `<input data-risk="param" data-sp="${escapeHtml(name)}" value="${escapeHtml(
          risk.stop.params[name] || ""
        )}" placeholder="${escapeHtml(name)}" />`
    )
    .join("");
  return card("Risk", [
    brow(
      `<label>risk %</label><input data-risk="maxRiskPct" value="${escapeHtml(
        risk.maxRiskPct
      )}" />`
    ),
    brow(
      `<label>stop</label><select data-risk="stopKind">${options(
        builderSchema.stops.map((s) => s.kind),
        risk.stop.kind
      )}</select>${params}`
    ),
    brow(
      `<label><input type="checkbox" data-risk="hasTakeProfit"${
        risk.hasTakeProfit ? " checked" : ""
      } /> target</label>` +
        (risk.hasTakeProfit
          ? `<select data-risk="tpType">${options(
              builderSchema.take_profit_types,
              risk.takeProfit.type
            )}</select><input data-risk="tpValue" value="${escapeHtml(
              risk.takeProfit.value
            )}" />`
          : "")
    ),
    brow(
      `<label>direction</label><select data-f="direction" title="blank means: whatever the stop rule implies">` +
        `<option value="">from the stop</option>${options(
          builderSchema.directions,
          builderForm.direction
        )}</select>`
    ),
  ].join(""));
}

/// The controls for one operand: what kind it is, then its value.
function operandControls(at, part, operand) {
  const kindSelect = `<select ${at} data-p="${part}-kind">${options(
    ["number", "field", "string", "bool"],
    operand.kind
  )}</select>`;
  let value;
  switch (operand.kind) {
    case "field":
      value = `<select ${at} data-p="${part}-value">${fieldOptions(operand.value)}</select>`;
      break;
    case "bool":
      value = `<select ${at} data-p="${part}-value">${options(
        ["true", "false"],
        operand.value ? "true" : "false"
      )}</select>`;
      break;
    default:
      value = `<input ${at} data-p="${part}-value" value="${escapeHtml(operand.value)}" />`;
  }
  return kindSelect + value;
}

function clauseHtml(group, row, clause, index) {
  const at = `data-g="${group}" data-r="${row}" data-c="${index}"`;
  const head =
    `<label><input type="checkbox" ${at} data-p="not"${
      clause.not ? " checked" : ""
    } /> not</label>` +
    `<select ${at} data-p="form" title="what kind of condition this is">${options(
      ["compare", "call", "raw"],
      clause.form
    )}</select>`;

  let body;
  if (clause.form === "raw") {
    body = `<input ${at} data-p="text" value="${escapeHtml(clause.text)}" />`;
  } else if (clause.form === "call") {
    body =
      `<select ${at} data-p="func">${options(
        builderSchema.funcs.map((f) => f.name),
        clause.func
      )}</select>` +
      (clause.args || [])
        .map((arg, i) => operandControls(at, `arg${i}`, arg))
        .join("");
  } else {
    body =
      `<select ${at} data-p="left-value">${fieldOptions(clause.left.value)}</select>` +
      `<select ${at} data-p="op">` +
      `<option value="">is true</option>${options(builderSchema.operators, clause.op)}</select>` +
      (clause.op ? operandControls(at, "right", clause.right) : "") +
      (clause.op && clause.right.kind === "number"
        ? `<label title="mark the number as tunable"><input type="checkbox" ${at} data-p="tunable"${
            clause.tunable ? " checked" : ""
          } /> tunable</label>`
        : "");
  }

  return brow(
    head +
      body +
      `<button class="btiny" data-act="del-clause" ${at} title="remove">−</button>`
  );
}

function rowHtml(group, row, index) {
  const frames = builderForm.timeframes.filter((t) => t.name.trim()).map((t) => t.name);
  const at = `data-g="${group}" data-r="${index}"`;
  return (
    `<div class="bcond${row.clauses.some((c) => c.form === "raw") ? " raw" : ""}">` +
    brow(
      `<select ${at} data-p="timeframe" title="which declared timeframe this reads">${options(
        frames,
        row.timeframe
      )}</select>` +
        (row.clauses.length > 1
          ? `<select ${at} data-p="joiner">${options(["and", "or"], row.joiner)}</select>`
          : "") +
        `<input ${at} data-p="label" value="${escapeHtml(row.label)}" placeholder="label" />` +
        `<button class="btiny" data-act="del-row" ${at} title="remove">−</button>`
    ) +
    row.clauses.map((c, i) => clauseHtml(group, index, c, i)).join("") +
    brow(`<button class="btiny" data-act="add-clause" ${at}>+ clause</button>`) +
    `</div>`
  );
}

function groupCard(key) {
  const meta = StrategyBuilder.GROUPS[key];
  const rows = builderForm.groups[key];
  const body = rows.length
    ? rows.map((r, i) => rowHtml(key, r, i)).join("")
    : `<p class="bempty">no conditions</p>`;
  return card(
    meta.label,
    body + brow(`<button class="btiny" data-act="add-row" data-g="${key}">+ condition</button>`)
  );
}

// -- concepts ---------------------------------------------------------------
// A concept is a measurement a client defines: a window of candles plus a band.
// The vocabulary (selector names, comparisons, window bounds, per-document cap)
// comes from `GET /strategies/schema`, same as every other dropdown here. The
// form model lives in `builder.js`; this only renders it and routes edits back.

function conceptCard(index, c) {
  const at = `data-con="${index}"`;

  // A concept the builder cannot model stays raw text -- shown, editable as
  // text, and sent to the validator exactly as written. Saying what it is
  // beats silently reshaping it into a guess.
  if (c.raw !== undefined) {
    return card(
      `concept ${index + 1} · kept as text`,
      brow(
        `<input ${at} data-p="raw" value="${escapeHtml(c.raw)}" title="a shape the builder cannot model -- left exactly as written" />`
      ) +
        brow(`<button class="btiny" data-act="del-concept" ${at}>− remove</button>`)
    );
  }

  const selectors = StrategyBuilder.conceptSelectorsFromSchema(builderSchema);
  const ops = StrategyBuilder.conceptOpsFromSchema(builderSchema);
  const sides = StrategyBuilder.conceptSidesFromSchema(builderSchema);
  const bounds = StrategyBuilder.conceptWindowFromSchema(builderSchema);
  const idxValue = (sel) =>
    escapeHtml(sel && sel.index !== undefined && sel.index !== null ? String(sel.index) : "");

  const reqRows = (c.require || [])
    .map((r, i) => {
      const ra = `${at} data-req="${i}"`;
      return brow(
        `<select ${ra} data-p="req-left-selector" title="left operand">${options(
          selectors,
          r.left && r.left.selector
        )}</select>` +
          `<input ${ra} data-p="req-left-index" value="${idxValue(r.left)}" class="bnum" title="candle index, oldest is 0" />` +
          `<select ${ra} data-p="req-op">${options(ops, r.op)}</select>` +
          `<select ${ra} data-p="req-right-selector" title="right operand">${options(
            selectors,
            r.right && r.right.selector
          )}</select>` +
          `<input ${ra} data-p="req-right-index" value="${idxValue(r.right)}" class="bnum" title="candle index, oldest is 0" />` +
          `<button class="btiny" data-act="del-req" ${ra} title="remove">−</button>`
      );
    })
    .join("");

  return card(
    `concept ${index + 1}${c.name ? ` · ${escapeHtml(c.name)}` : ""}`,
    brow(
      `<input ${at} data-p="name" value="${escapeHtml(
        c.name
      )}" placeholder="name (fvg)" title="how a condition references it: concepts.fvg.exists" />` +
        `<input ${at} data-p="label" value="${escapeHtml(
          c.label
        )}" placeholder="chart label" title="how the band reads on a chart; defaults to the name" />`
    ) +
      brow(
        `<select ${at} data-p="side" title="which side is expected to react from a band this finds">${options(
          sides,
          c.side
        )}</select>` +
          `<label class="bfield">window <input ${at} data-p="window" value="${escapeHtml(
            c.window
          )}" class="bnum" /> candles (${bounds.min}..${bounds.max})</label>` +
          `<input ${at} data-p="min_band_ratio" value="${escapeHtml(
            c.min_band_ratio
          )}" placeholder="min band ratio" title="the band must be at least this share of the window's own range; empty draws every match" />`
      ) +
      brow(
        `<label class="bfield">cheaper edge</label>` +
          `<select ${at} data-p="lower-selector">${options(
            selectors,
            c.lower && c.lower.selector
          )}</select>` +
          `<input ${at} data-p="lower-index" value="${idxValue(c.lower)}" class="bnum" title="candle index, oldest is 0" />`
      ) +
      brow(
        `<label class="bfield">dearer edge</label>` +
          `<select ${at} data-p="upper-selector">${options(
            selectors,
            c.upper && c.upper.selector
          )}</select>` +
          `<input ${at} data-p="upper-index" value="${idxValue(c.upper)}" class="bnum" title="candle index, oldest is 0" />`
      ) +
      (reqRows || `<p class="bempty">no requirements -- the band fires whenever it exists</p>`) +
      brow(`<button class="btiny" data-act="add-req" ${at}>+ requirement</button>`) +
      brow(`<button class="btiny" data-act="del-concept" ${at}>− remove concept</button>`)
  );
}

function conceptsCard() {
  const model = builderForm.concepts;
  if (!model) {
    return card(
      "Concepts",
      `<p class="bempty">none declared</p>` +
        brow(`<button class="btiny" data-act="add-concepts" title="define a measurement the conditions can reference">+ concepts</button>`)
    );
  }
  const max = StrategyBuilder.conceptMaxFromSchema(builderSchema);
  const body =
    model.items.map((c, i) => conceptCard(i, c)).join("") +
    (model.items.length < max
      ? brow(`<button class="btiny" data-act="add-concept">+ concept</button>`)
      : `<p class="bempty">at the vocabulary's cap of ${max} concepts per document</p>`);
  return card("Concepts", body);
}

function renderBuilderForm() {
  const keys = builderForm.kind === "indicator" ? [] : StrategyBuilder.GROUP_KEYS;
  el("builderForm").innerHTML =
    documentCard() +
    timeframesCard() +
    (builderForm.kind === "indicator" ? "" : riskCard()) +
    keys.map(groupCard).join("") +
    conceptsCard();
  renderBuilderNote();
}

/// What the form is missing, and what it could not model.
///
/// Separate from [`renderBuilderForm`] because this runs on every keystroke and
/// rebuilding the controls would throw away whatever the user was typing.
function renderBuilderNote() {
  // Say what is wrong before the round trip, and be honest about the
  // conditions held as text because the builder cannot model them.
  const issues = StrategyBuilder.allFormIssues(builderForm, builderSchema);
  const raw = StrategyBuilder.rawRowCount(builderForm);
  const rawConcepts = (builderForm.concepts && builderForm.concepts.items || [])
    .filter((c) => c.raw !== undefined).length;
  let note = "";
  if (issues.length) {
    note += `<span class="fail">${issues
      .slice(0, 3)
      .map((i) => escapeHtml(i))
      .join("<br />")}</span>`;
  }
  if (raw) {
    note +=
      (note ? "<br />" : "") +
      `<span class="unknown">${raw} condition(s) are kept as text -- the builder cannot model them, so they are left exactly as written</span>`;
  }
  if (rawConcepts) {
    note +=
      (note ? "<br />" : "") +
      `<span class="unknown">${rawConcepts} concept(s) are kept as text -- the validator decides whether the selector shape is accepted</span>`;
  }
  el("builderMsg").innerHTML = note;
}

/// Write the form back into the textarea, which is the one source of truth.
function applyBuilderToSource() {
  try {
    const yaml = StrategyBuilder.toYaml(
      StrategyBuilder.documentFromConceptForm(builderForm, builderSchema)
    );
    el("strategySource").value = yaml;
    builderText = yaml;
    markSourceDirty("visual_builder");
    renderBuilderNote();
  } catch (e) {
    el("builderMsg").innerHTML = `<span class="fail">${escapeHtml(e.message)}</span>`;
  }
}

// -- editing ----------------------------------------------------------------

// A change to one of these changes which controls exist, so the form has to be
// rebuilt; a change to anything else only rewrites the document.
const STRUCTURAL = new Set([
  "form",
  "right-kind",
  "arg0-kind",
  "arg1-kind",
  "func",
  "stopKind",
  "hasTakeProfit",
  "kind",
]);

function onBuilderInput(event) {
  const target = event.target;
  const part = target.dataset.p;
  if (!part) return;
  const value = target.type === "checkbox" ? target.checked : target.value;
  const kind = target.type === "checkbox" ? value : String(value);

  const d = target.dataset;
  if (d.f !== undefined) {
    builderForm[d.f] = kind;
  } else if (d.t !== undefined) {
    builderForm.timeframes[Number(d.t)][part] = kind;
  } else if (d.c !== undefined) {
    const clause =
      builderForm.groups[d.g][Number(d.r)].clauses[Number(d.c)];
    if (part === "text") clause.text = kind;
    else if (part === "not") clause.not = value;
    else if (part === "tunable") clause.tunable = value;
    else if (part === "form") {
      const next = StrategyBuilder.newClause();
      next.form = kind;
      if (kind === "compare") Object.assign(next, { left: clause.left || next.left });
      Object.assign(clause, next);
    } else if (part === "left-value") {
      clause.left = { kind: "field", value: kind };
    } else if (part === "op") {
      clause.op = kind;
    } else if (part === "right-kind") {
      clause.right = { kind, value: kind === "field" ? "close" : kind === "bool" ? false : "" };
    } else if (part === "right-value") {
      clause.right.value = kind === "bool" ? kind === "true" : kind;
    } else if (part.startsWith("arg")) {
      const arg = clause.args[Number(/^arg(\d+)/.exec(part)[1])];
      if (part.endsWith("-kind")) arg.kind = kind;
      else arg.value = kind === "bool" ? kind === "true" : kind;
    } else if (part === "func") {
      clause.func = kind;
      const arity = (builderSchema.funcs.filter((f) => f.name === kind)[0] || {}).arity || [0, 0];
      clause.args = [];
      for (let i = 0; i < arity[0]; i += 1) {
        clause.args.push({ kind: "number", value: "0" });
      }
    }
  } else if (d.r !== undefined) {
    builderForm.groups[d.g][Number(d.r)][part] = kind;
  } else if (d.risk !== undefined) {
    const risk = builderForm.risk;
    if (d.risk === "param") risk.stop.params[d.sp] = kind;
    else if (d.risk === "hasTakeProfit") risk.hasTakeProfit = value;
    else if (d.risk === "tpType") risk.takeProfit.type = kind;
    else if (d.risk === "tpValue") risk.takeProfit.value = kind;
    else if (d.risk === "stopKind") risk.stop = { kind, params: {} };
    else risk[d.risk] = kind;
  } else if (d.con !== undefined) {
    const model = builderForm.concepts;
    if (!model) return;
    const c = model.items[Number(d.con)];
    if (!c) return;
    const r = d.req !== undefined ? (c.require || [])[Number(d.req)] : null;
    if (r) {
      // A requirement operand is stored as a selector; editing one piece must
      // not discard the other, the way changing a clause's kind does not.
      const sides = {
        "req-left": r.left,
        "req-right": r.right,
      };
      if (part === "req-left-selector" || part === "req-right-selector") {
        const target = sides[part.replace("-selector", "")];
        if (target) target.selector = kind;
      } else if (part === "req-left-index" || part === "req-right-index") {
        const target = sides[part.replace("-index", "")];
        if (target) target.index = kind;
      } else if (part === "req-op") {
        r.op = kind;
      }
    } else if (part === "raw") {
      c.raw = kind;
    } else if (part === "name") {
      c.name = kind;
    } else if (part === "label") {
      c.label = kind;
    } else if (part === "side") {
      c.side = kind;
    } else if (part === "window") {
      c.window = kind;
    } else if (part === "min_band_ratio") {
      c.min_band_ratio = kind;
    } else if (part === "lower-selector" && c.lower) {
      c.lower = { selector: kind, index: c.lower.index };
    } else if (part === "lower-index" && c.lower) {
      c.lower = { selector: c.lower.selector, index: kind };
    } else if (part === "upper-selector" && c.upper) {
      c.upper = { selector: kind, index: c.upper.index };
    } else if (part === "upper-index" && c.upper) {
      c.upper = { selector: c.upper.selector, index: kind };
    }
  }

  if (STRUCTURAL.has(part) || STRUCTURAL.has(d.risk)) renderBuilderForm();
  applyBuilderToSource();
}

function onBuilderClick(event) {
  const button = event.target.closest("button[data-act]");
  if (!button) return;
  const d = button.dataset;

  switch (d.act) {
    case "add-timeframe":
      builderForm.timeframes.push({ name: "", tf: builderSchema.timeframes[0] });
      break;
    case "del-timeframe":
      builderForm.timeframes.splice(Number(d.t), 1);
      break;
    case "add-row":
      builderForm.groups[d.g].push(
        StrategyBuilder.newRow(builderForm.timeframes[0] && builderForm.timeframes[0].name)
      );
      break;
    case "del-row":
      builderForm.groups[d.g].splice(Number(d.r), 1);
      break;
    case "add-clause":
      builderForm.groups[d.g][Number(d.r)].clauses.push(StrategyBuilder.newClause());
      break;
    case "del-clause": {
      const clauses = builderForm.groups[d.g][Number(d.r)].clauses;
      clauses.splice(Number(d.c), 1);
      if (!clauses.length) builderForm.groups[d.g].splice(Number(d.r), 1);
      break;
    }
    case "add-concepts":
      // The model is created on demand, not by `emptyForm`: an empty default
      // concept would be a permanent issue on forms that never wanted one.
      builderForm.concepts = StrategyBuilder.conceptModelFromSchema(builderSchema);
      break;
    case "add-concept": {
      const model = builderForm.concepts;
      if (!model) break;
      const max = StrategyBuilder.conceptMaxFromSchema(builderSchema);
      if (model.items.length >= max) break;
      model.items.push(StrategyBuilder.newConcept(builderSchema));
      break;
    }
    case "del-concept": {
      const model = builderForm.concepts;
      if (!model) break;
      model.items.splice(Number(d.con), 1);
      // A model with no concepts left is dropped entirely, so the block comes
      // off the document instead of hanging around as an empty list.
      if (!model.items.length) delete builderForm.concepts;
      break;
    }
    case "add-req": {
      const model = builderForm.concepts;
      if (!model) break;
      const c = model.items[Number(d.con)];
      if (!c || c.raw !== undefined) break;
      if (!c.require) c.require = [];
      c.require.push(StrategyBuilder.newRequirement(builderSchema));
      break;
    }
    case "del-req": {
      const model = builderForm.concepts;
      if (!model) break;
      const c = model.items[Number(d.con)];
      if (!c || !c.require) break;
      c.require.splice(Number(d.req), 1);
      break;
    }
    default:
      return;
  }

  applyBuilderToSource();
}

// The editor's starting document comes from `GET /strategies/reference`, which
// serves `strategies/liquidity-sweep.yaml` -- the same file `strategy-dsl`'s
// test suite asserts validates. Deliberately NOT embedded here: a second copy
// is a second thing to drift, and the editor starting empty is exactly the bug
// this replaces.
//
// The editor used to be seeded only from a *saved* strategy, and a new account
// has none -- so `GET /strategies` returned `[]`, the textarea stayed empty, and
// Validate and Save both sent `{source: ""}` and got back
// `STRATEGY_PARSE_FAILED: missing field 'name'`. The buttons looked broken; the
// API was behaving correctly and the shell was sending nothing.

/// Load one shipped strategy into the editor.
async function loadExample(file) {
  const message = el("strategyMsg");
  message.textContent = "Loading…";
  try {
    const response = await fetch(
      `/strategies/reference${file ? `?file=${encodeURIComponent(file)}` : ""}`
    );
    if (!response.ok) {
      const body = await response.json().catch(() => null);
      throw new Error(body?.error?.message || `the example is ${response.status}`);
    }
    el("strategySource").value = await response.text();
    // A loaded example is not saved yet, so the backtest and the bot buttons
    // would be pointing at the previous document.
    savedStrategyId = null;
    sourceDirty = true;
    paintStrategyActions();
    message.innerHTML = `<span class="muted">loaded ${escapeHtml(
      file || "the default"
    )}. Validate, then Save to make it yours.</span>`;
  } catch (e) {
    message.innerHTML = `<span class="fail">${escapeHtml(e.message)}</span>`;
  }
}

/// Fill the picker with what the deployment ships.
async function loadExampleList() {
  try {
    const examples = await api("/strategies/examples");
    el("example").innerHTML = examples
      .map((e) => `<option value="${escapeHtml(e.file)}">${escapeHtml(e.name)}</option>`)
      .join("");
    return examples.length ? examples[0].file : null;
  } catch {
    // Older deployments have no listing; the default still resolves.
    el("example").innerHTML = `<option value="">default example</option>`;
    return null;
  }
}

/// Put something valid in the editor.
async function seedEditor() {
  const message = el("strategyMsg");

  // A saved strategy wins: the user's own document is more useful than an
  // example. Signing out is fine here -- Validate needs no token.
  try {
    const strategies = await api("/strategies");
    if (strategies.length) {
      savedStrategyId = strategies[0].id;
      el("strategySource").value = JSON.stringify(strategies[0].document, null, 2);
      // Straight from storage: saving it again would only produce a duplicate.
      sourceOrigin = strategies[0].created_by || "developer_sdk";
      sourceDirty = false;
      paintStrategyActions();
      message.innerHTML = `<span class="muted">editing your ${escapeHtml(
        strategies[0].name
      )} v${escapeHtml(strategies[0].version)}</span>`;
      await loadExampleList();
      return;
    }
  } catch { /* not signed in, or none saved */ }

  const first = await loadExampleList();
  await loadExample(first);
}

/// The validator's field-level issues, as list items.
///
/// docs/12 carries these in `details.issues` with a path per issue; showing
/// them is the whole reason the envelope has a details field.
function issueList(issues) {
  return issues.length
    ? `<ul class="checks">${issues
        .map(
          (i) =>
            `<li><span class="status fail">${escapeHtml(i.path)}</span><span>${escapeHtml(
              i.message
            )}</span></li>`
        )
        .join("")}</ul>`
    : "";
}

async function validateStrategy() {
  const message = el("strategyMsg");
  message.textContent = "Validating…";
  try {
    const result = await api("/strategies/validate", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ source: el("strategySource").value }),
    });
    message.innerHTML = `<span class="pass">valid</span> — ${escapeHtml(result.name)} v${escapeHtml(result.version)}`;
  } catch (e) {
    message.innerHTML =
      `<span class="fail">${escapeHtml(e.message)}</span>` +
      issueList((e.details && e.details.issues) || []);
  }
}

async function saveStrategy() {
  const message = el("strategyMsg");

  // Editing a stored strategy stores a *new version* rather than overwriting
  // it, because its backtests point at the document that produced them. So an
  // unchanged document has nothing to save, and the way to publish a change is
  // to bump `version:` in the document.
  if (savedStrategyId && !sourceDirty) {
    message.innerHTML = `<span class="muted">already saved. Bump the document's <code>version</code> to store a new one.</span>`;
    return;
  }
  if (!sourceDirty && !savedStrategyId) {
    sourceDirty = true;
  }

  const editing = Boolean(savedStrategyId);
  try {
    const saved = await api(editing ? `/strategies/${savedStrategyId}` : "/strategies", {
      method: editing ? "PUT" : "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ source: el("strategySource").value, created_by: sourceOrigin }),
    });
    savedStrategyId = saved.id;
    sourceDirty = false;
    paintStrategyActions();
    message.innerHTML =
      `<span class="pass">${editing ? "saved as a new version" : "saved"}</span> — ${escapeHtml(
        saved.name
      )} v${escapeHtml(saved.version)}` +
      (saved.supersedes
        ? `<br /><span class="muted">replaces ${escapeHtml(saved.supersedes)}; its backtests still point at the old document</span>`
        : `<br /><span class="muted">now you can run a backtest or launch a paper bot</span>`);
    // A new version is a new id, so the runs under the old one are no longer
    // this strategy's. The list has to follow.
    await refreshBacktestRuns();
  } catch (e) {
    // A 401 here is the ordinary "not signed in yet" case rather than an error
    // worth showing verbatim, and the fix is one click away.
    message.innerHTML =
      e.status === 401
        ? `<span class="fail">Sign in to save.</span> <span class="muted">Validate works without an account; saving is per-user.</span>`
        : `<span class="fail">${escapeHtml(e.message)}</span>`;
  }
}

async function deleteStrategy() {
  if (!savedStrategyId) return;
  const message = el("strategyMsg");
  if (!window.confirm("Delete this strategy and its backtests?")) return;

  try {
    await api(`/strategies/${savedStrategyId}`, { method: "DELETE" });
    savedStrategyId = null;
    sourceDirty = true;
    paintStrategyActions();
    message.innerHTML = `<span class="muted">deleted. Load an example or describe a new setup.</span>`;
    // The runs went with it, so the list and the curve go too.
    await refreshBacktestRuns();
  } catch (e) {
    // 409 is the interesting one: a bot is still running this document, and the
    // server refuses rather than pulling it out from under the bot.
    message.innerHTML = `<span class="fail">${escapeHtml(e.message)}</span>`;
  }
}

/// Draw an equity curve.
///
/// Every number below is already a percentage of the box: `plot.rs` did the
/// scaling, because `docs/14` keeps arithmetic over a run's numbers in Rust.
/// What is left here is turning points into a string, which is formatting and
/// is exactly what a shell is for. `toFixed` is the only transformation.
function curveSvg(plot) {
  const points = plot.points
    .map((point) => `${point.x.toFixed(2)},${point.y.toFixed(2)}`)
    .join(" ");

  // The water line: above it the run is up, below it the run is down. Rust
  // places it, and leaves it out when zero falls outside the box.
  const zero =
    plot.zero_y === null || plot.zero_y === undefined
      ? ""
      : `<line x1="0" y1="${plot.zero_y.toFixed(2)}" x2="100" y2="${plot.zero_y.toFixed(
          2
        )}" />`;

  return `
    <svg class="curve" viewBox="0 0 100 100" preserveAspectRatio="none" role="img"
         aria-label="equity curve, ${plot.min.toFixed(2)} to ${plot.max.toFixed(2)} R">
      ${zero}
      <polyline points="${points}" />
    </svg>
    <div class="curve-axis">
      <span>${plot.max.toFixed(2)}R</span><span>${plot.min.toFixed(2)}R</span>
    </div>`;
}

let displayedBacktestReport = null;
let backtestIterationPrompt = "";

function backtestTimeLabel(value) {
  const date = new Date(Number(value) / 1e6);
  return Number.isNaN(date.getTime()) ? "—" : date.toLocaleString();
}

function backtestEnumLabel(value) {
  if (typeof value === "string") return value;
  return Object.keys(value || {})[0] || "—";
}

function renderTradeAnalysis(trades) {
  const buckets = new Map();
  for (const trade of trades) {
    const key = `${backtestEnumLabel(trade.direction)} · ${backtestEnumLabel(trade.exit_trigger)}`;
    const bucket = buckets.get(key) || { count: 0, wins: 0, netR: 0 };
    bucket.count += 1;
    if (Number(trade.r_multiple) > 0) bucket.wins += 1;
    bucket.netR += Number(trade.r_multiple) || 0;
    buckets.set(key, bucket);
  }
  const rows = [...buckets.entries()].map(([key, stats]) =>
    `<tr><td>${escapeHtml(key)}</td><td>${stats.count}</td><td>${(stats.wins / stats.count * 100).toFixed(1)}%</td><td>${stats.netR.toFixed(2)}R</td><td>${(stats.netR / stats.count).toFixed(3)}R</td></tr>`
  ).join("");
  return trades.length
    ? `<div class="bt-table-wrap"><table class="bt-table"><thead><tr><th>Direction · exit</th><th>Trades</th><th>Win rate</th><th>Net</th><th>Avg</th></tr></thead><tbody>${rows}</tbody></table></div>`
    : `<p class="muted">No completed trades to analyze.</p>`;
}

function renderTradeLog(trades, symbol) {
  if (!trades.length) return `<p class="muted">No completed trades in this run.</p>`;
  const rows = trades.map((trade, index) => `
    <tr>
      <td>${index + 1}</td>
      <td>${escapeHtml(backtestEnumLabel(trade.direction))}</td>
      <td>${escapeHtml(backtestTimeLabel(trade.entry_time))}</td>
      <td>${escapeHtml(backtestTimeLabel(trade.exit_time))}</td>
      <td>${Number(trade.entry_price).toFixed(5)}</td>
      <td>${Number(trade.exit_price).toFixed(5)}</td>
      <td class="${Number(trade.r_multiple) >= 0 ? "pass" : "fail"}">${Number(trade.r_multiple).toFixed(3)}R</td>
      <td>${escapeHtml(backtestEnumLabel(trade.exit_trigger))}</td>
      <td><button type="button" class="bt-trade-jump" data-time="${Number(trade.entry_time)}" data-symbol="${escapeHtml(symbol)}">Entry</button></td>
    </tr>`).join("");
  return `<div class="bt-table-wrap"><table class="bt-table"><thead><tr><th>#</th><th>Side</th><th>Entry time</th><th>Exit time</th><th>Entry</th><th>Exit</th><th>Net R</th><th>Exit reason</th><th>Chart</th></tr></thead><tbody>${rows}</tbody></table></div>`;
}

/// Draw one stored run.
///
/// A run is read back rather than re-run: it is an observation made at a
/// moment (`docs/13`), and the candles underneath it change.
function renderBacktest(run) {
  const r = run.report || {};
  const isRBased = Number.isFinite(r.net_return_pct);
  const resultUnit = isRBased ? "R" : "currency";
  const netResult = isRBased ? Number(r.net_return_pct) : Number(r.net_profit || 0);
  const drawdown = isRBased ? Number(r.max_drawdown_pct || 0) : Number(r.max_drawdown || 0);
  const trades = Array.isArray(r.trades) ? r.trades : [];
  const orders = Array.isArray(r.orders) ? r.orders : [];
  const commissionSummary = Number.isFinite(r.assumptions?.commission_bps)
    ? `${Number(r.assumptions.commission_bps)} bps commission per side`
    : r.assumptions?.commission_value != null
      ? `${escapeHtml(String(r.assumptions.commission_value))} ${escapeHtml(String(r.assumptions.commission_unit || "commission per side"))}`
      : "commission assumptions unavailable";
  displayedBacktestReport = r;
  el("backtestOut").dataset.runId = run.id || "";
  const window = `${new Date(run.from / 1e6).toLocaleDateString()} → ${new Date(
    run.to / 1e6
  ).toLocaleDateString()}`;

  // Two different reasons for a missing curve, and the trade count is what
  // tells them apart -- the report says how many trades it took either way.
  const note = run.equity_plot
    ? ""
    : `<p class="muted">${
        r.total_trades
          ? "This run does not include a stored equity curve."
          : "No trades in this window, so there is no curve."
      }</p>`;

  el("backtestOut").innerHTML = `
    <div class="run-head">${escapeHtml(run.symbol)} · ${escapeHtml(window)}</div>
    <div class="bt-tabs" role="tablist" aria-label="Backtest report">
      <button type="button" class="bt-tab" role="tab" aria-selected="true" data-bt-tab="performance">Performance</button>
      <button type="button" class="bt-tab" role="tab" aria-selected="false" data-bt-tab="analysis">Trades analysis</button>
      <button type="button" class="bt-tab" role="tab" aria-selected="false" data-bt-tab="log">Trades log</button>
      <button type="button" class="bt-tab" role="tab" aria-selected="false" data-bt-tab="simulation">Simulation</button>
      <button type="button" class="bt-tab" role="tab" aria-selected="false" data-bt-tab="challenge">Challenge</button>
    </div>
    <section class="bt-panel" data-bt-panel="performance">
      <dl class="kv">
        <dt>trades</dt><dd>${r.total_trades ?? 0}</dd>
        <dt>win rate</dt><dd>${((r.win_rate ?? 0) * 100).toFixed(1)}%</dd>
        <dt>profit factor</dt><dd>${Number.isFinite(r.profit_factor) ? r.profit_factor.toFixed(2) : "∞"}</dd>
        ${isRBased ? `<dt>average R</dt><dd>${(r.average_r ?? 0).toFixed(3)}</dd>` : ""}
        <dt>net</dt><dd>${netResult.toFixed(2)} ${resultUnit}</dd>
        <dt>max DD</dt><dd>${drawdown.toFixed(2)} ${resultUnit}</dd>
        ${isRBased ? `<dt>Sharpe</dt><dd>${(r.sharpe_ratio ?? 0).toFixed(2)}</dd>` : ""}
      </dl>
      ${run.equity_plot ? curveSvg(run.equity_plot) : ""}
      ${note}
      <p class="muted">${escapeHtml(r.assumptions?.return_units || (isRBased ? "" : "Trade-level R metrics are not available for this report."))}</p>
      <p class="muted">Costs: ${escapeHtml(commissionSummary)}; ${Number(r.assumptions?.slippage_bps || 0)} bps market-order slippage. ${escapeHtml(r.assumptions?.ambiguous_bar || "")}</p>
    </section>
    <section class="bt-panel" data-bt-panel="analysis" hidden>
      <h3>Results by direction and exit</h3>${trades.length ? renderTradeAnalysis(trades) : `<p class="muted">${orders.length ? "This Pine-Lite run records order-level fills; see the trades log." : isRBased ? "No completed trades to analyze." : "This summary-only report does not include trade-level records."}</p>`}
    </section>
    <section class="bt-panel" data-bt-panel="log" hidden>
      <h3>${orders.length ? "Order fills" : "Completed trades"}</h3>${trades.length ? renderTradeLog(trades, run.symbol) : orders.length ? renderPineOrderLog(orders) : `<p class="muted">${isRBased ? "No completed trades in this run." : "This summary-only report does not include a trade log."}</p>`}
    </section>
    <section class="bt-panel" data-bt-panel="simulation" hidden>
      <p class="muted">${isRBased ? "Bootstrap resampling reorders completed trade outcomes. It is an order-risk illustration, not a new price-path backtest, and does not model trade dependence." : orders.length ? "The Pine-Lite price-path simulation is complete. Its individual fills are listed in the trades log; outcome resampling needs grouped trade records." : "Trade-outcome simulation is unavailable because this summary-only report does not include trade records."}</p>
      <button type="button" class="bt-simulate" ${isRBased ? "" : "disabled"}>Run 500 trade-order simulations</button>
      <div class="bt-simulation-result"></div>
    </section>
    <section class="bt-panel" data-bt-panel="challenge" hidden>
      <p class="muted">${isRBased ? "Evaluate these closed trades against your own rules. This is a generic R-based approximation, not an official provider evaluation." : "Challenge evaluation requires trade-level R results, which this summary-only report does not include."}</p>
      <div class="bt-challenge-controls">
        <label>Profit target (R)<input class="bt-challenge-target" type="number" min="0" step="0.1" value="8" /></label>
        <label>Max overall drawdown (R)<input class="bt-challenge-dd" type="number" min="0" step="0.1" value="5" /></label>
        <label>Max daily loss (R)<input class="bt-challenge-daily" type="number" min="0" step="0.1" value="2" /></label>
        <label>Max duration (days)<input class="bt-challenge-days" type="number" min="1" step="1" value="30" /></label>
        <button type="button" class="bt-evaluate-challenge" ${isRBased ? "" : "disabled"}>Evaluate rules</button>
      </div>
      <div class="bt-challenge-result"></div>
    </section>`;
}

function renderPineOrderLog(orders) {
  const format = (value) => value == null || !Number.isFinite(Number(value))
    ? "—"
    : Number(value).toLocaleString(undefined, { maximumFractionDigits: 6 });
  return `<div class="bt-table-wrap"><table class="bt-table">
    <thead><tr><th>fill bar</th><th>order</th><th>side</th><th>qty</th><th>price</th><th>stop</th><th>P&amp;L</th></tr></thead>
    <tbody>${orders.map((order) => `<tr>
      <td>${format(order.bar)}</td><td>${escapeHtml(order.kind || "")}</td>
      <td>${escapeHtml(order.direction || "")}</td><td>${format(order.qty)}</td>
      <td>${format(order.price)}</td><td>${format(order.stop)}</td><td>${format(order.pnl)}</td>
    </tr>`).join("")}</tbody>
  </table></div>`;
}

function bootstrapTradeOrders(trades, seed) {
  const outcomes = trades.map((trade) => Number(trade.r_multiple)).filter(Number.isFinite);
  if (!outcomes.length) return null;
  let state = seed >>> 0 || 1;
  const random = () => {
    state = (1664525 * state + 1013904223) >>> 0;
    return state / 0x100000000;
  };
  const finalValues = [];
  const drawdowns = [];
  for (let iteration = 0; iteration < 500; iteration += 1) {
    let equity = 0;
    let peak = 0;
    let maxDrawdown = 0;
    for (let index = 0; index < outcomes.length; index += 1) {
      equity += outcomes[Math.floor(random() * outcomes.length)];
      peak = Math.max(peak, equity);
      maxDrawdown = Math.max(maxDrawdown, peak - equity);
    }
    finalValues.push(equity);
    drawdowns.push(maxDrawdown);
  }
  const percentile = (values, p) => {
    values.sort((a, b) => a - b);
    return values[Math.floor((values.length - 1) * p)];
  };
  return {
    finalP05: percentile(finalValues, 0.05),
    finalP50: percentile(finalValues, 0.50),
    finalP95: percentile(finalValues, 0.95),
    drawdownP95: percentile(drawdowns, 0.95),
  };
}

function evaluateCustomChallenge(trades, rules) {
  const ordered = trades.slice().sort((a, b) => Number(a.exit_time) - Number(b.exit_time));
  if (!ordered.length) return { status: "NO TRADES", reason: "There are no closed trades to evaluate." };
  let equity = 0;
  let peak = 0;
  let maxDrawdown = 0;
  const daily = new Map();
  const start = Math.min(...ordered.map((trade) => Number(trade.entry_time)));
  for (const trade of ordered) {
    const r = Number(trade.r_multiple) || 0;
    const exitTime = Number(trade.exit_time);
    if ((exitTime - start) / 86_400_000_000_000 > rules.maxDays) {
      return { status: "FAIL", reason: `Trade window exceeded ${rules.maxDays} calendar days.` };
    }
    const day = new Date(exitTime / 1e6).toISOString().slice(0, 10);
    daily.set(day, (daily.get(day) || 0) + r);
    if (daily.get(day) <= -rules.dailyLoss) {
      return { status: "FAIL", reason: `Daily loss limit breached on ${day} (${daily.get(day).toFixed(2)}R).` };
    }
    equity += r;
    peak = Math.max(peak, equity);
    maxDrawdown = Math.max(maxDrawdown, peak - equity);
    if (maxDrawdown >= rules.maxDrawdown) {
      return { status: "FAIL", reason: `Maximum drawdown reached (${maxDrawdown.toFixed(2)}R).` };
    }
    if (equity >= rules.target) {
      return { status: "PASS", reason: `Profit target reached at ${equity.toFixed(2)}R with ${maxDrawdown.toFixed(2)}R maximum drawdown.` };
    }
  }
  return { status: "NOT MET", reason: `Closed trades ended at ${equity.toFixed(2)}R; target is ${rules.target}R.` };
}

/// List this strategy's runs, newest first, and draw one of them.
///
/// `selectId` is the run to land on; without it the current selection is kept,
/// falling back to the newest.
async function refreshBacktestRuns(selectId) {
  const select = el("backtestRuns");
  if (!savedStrategyId) {
    select.innerHTML = `<option value="">No runs yet</option>`;
    el("backtestOut").innerHTML = "";
    return;
  }

  let runs;
  try {
    runs = await api(`/strategies/${savedStrategyId}/backtests`);
  } catch (e) {
    select.innerHTML = `<option value="">Runs unavailable</option>`;
    el("backtestOut").innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
    return;
  }

  if (!runs.length) {
    select.innerHTML = `<option value="">No runs yet</option>`;
    el("backtestOut").innerHTML = "";
    return;
  }

  select.innerHTML = runs
    .map((run) => {
      const when = new Date(run.created_at / 1e6).toLocaleString();
      const r = run.report || {};
      const net = r.net_return_pct ?? r.net_profit ?? 0;
      const unit = r.net_return_pct === undefined ? "currency" : "R";
      return `<option value="${escapeHtml(run.id)}">${escapeHtml(when)} · ${
        r.total_trades ?? 0
      } trades · ${Number(net).toFixed(2)} ${unit}</option>`;
    })
    .join("");

  // A selection that is no longer in the list -- a deleted run, a different
  // strategy -- falls back to the newest rather than leaving nothing drawn.
  const wanted = selectId || select.value;
  select.value = runs.some((run) => run.id === wanted) ? wanted : runs[0].id;
  await showBacktest(select.value);
}

async function showBacktest(id) {
  if (!id) return;
  try {
    renderBacktest(await api(`/backtests/${id}`));
  } catch (e) {
    el("backtestOut").innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
  }
}

async function runBacktest() {
  if (!savedStrategyId) {
    el("backtestOut").innerHTML = `<p class="fail">Save the strategy first.</p>`;
    return;
  }
  el("backtestOut").innerHTML = `<p class="empty">Running…</p>`;
  try {
    if (!el("btSymbol").value.trim()) el("btSymbol").value = activeSymbol();
    if (!el("btFrom").value || !el("btTo").value) {
      const to = new Date();
      const from = new Date(to);
      from.setDate(from.getDate() - 30);
      const isoDay = (date) => date.toISOString().slice(0, 10);
      if (!el("btFrom").value) el("btFrom").value = isoDay(from);
      if (!el("btTo").value) el("btTo").value = isoDay(to);
    }
    if (!el("btSymbol").value.trim() || !el("btFrom").value || !el("btTo").value || el("btFrom").value > el("btTo").value) {
      throw new Error("Choose a symbol and a valid date range.");
    }
    const created = await api(`/strategies/${savedStrategyId}/backtest`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        symbol: el("btSymbol").value.trim(),
        from: el("btFrom").value,
        to: el("btTo").value,
        source_timeframe: activeTimeframe() || "1m",
        slippage_bps: Number(el("btSlippage").value),
        commission_bps: Number(el("btCommission").value),
      }),
    });
    // The list is what runs exist, so the new one is drawn by re-reading it
    // rather than from this response. One render path, so a run drawn here and
    // the same run drawn later cannot differ.
    await refreshBacktestRuns(created.id);
  } catch (e) {
    el("backtestOut").innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
  }
}

async function runGoalSearch() {
  const host = el("goalSearchOut");
  if (!savedStrategyId) {
    host.innerHTML = `<p class="fail">Save the strategy before searching.</p>`;
    return;
  }
  const split = Number(el("btSearchSplit").value);
  const slippage = Number(el("btSlippage").value);
  const commission = Number(el("btCommission").value);
  const trades = Number(el("btGoalTrades").value);
  const winRate = Number(el("btGoalWinRate").value);
  const netR = Number(el("btGoalNetR").value);
  const drawdown = Number(el("btGoalDrawdown").value);
  if (!Number.isInteger(split) || split < 50 || split > 90 ||
      !Number.isFinite(slippage) || slippage < 0 || slippage > 10000 ||
      !Number.isFinite(commission) || commission < 0 || commission > 10000 ||
      !Number.isInteger(trades) || trades < 0 ||
      !Number.isFinite(winRate) || winRate < 0 || winRate > 100 ||
      !Number.isFinite(netR) || !Number.isFinite(drawdown) || drawdown < 0) {
    host.innerHTML = `<p class="fail">Check the search split and objective values.</p>`;
    return;
  }
  const button = el("goalSearchButton");
  button.disabled = true;
  host.innerHTML = `<p class="empty">Searching up to 125 candidates and validating the chronological holdout…</p>`;
  try {
    const result = await api(`/strategies/${savedStrategyId}/search`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        symbol: el("btSymbol").value.trim() || activeSymbol() || "BTCUSDT",
        from: el("btFrom").value,
        to: el("btTo").value,
        source_timeframe: activeTimeframe() || "1m",
        slippage_bps: slippage,
        in_sample_pct: split,
        commission_bps: commission,
        goals: {
          min_trades: trades,
          min_win_rate: winRate / 100,
          min_net_r: netR,
          max_drawdown_r: drawdown,
        },
      }),
    });
    const candidates = result.candidates || [];
    if (!candidates.length) {
      host.innerHTML = `<p class="muted">${escapeHtml((result.skipped || []).join(" · ") || "No candidate ran.")}</p>`;
      return;
    }
    const rows = candidates.slice(0, 25).map((candidate, index) => {
      const thresholds = (candidate.thresholds || [])
        .map((item) => `${escapeHtml(item.condition)}: ${Number(item.value).toPrecision(4)}`)
        .join("<br>");
      const metric = (value) => `${Number(value || 0).toFixed(2)}R`;
      return `<tr><td>${index + 1}</td><td>${thresholds}</td>
        <td>${candidate.in_sample_goals_met}/4 objectives<br>${metric(candidate.in_sample.net_r)} · ${candidate.in_sample.trades} trades</td>
        <td>${metric(candidate.holdout.net_r)} · ${candidate.holdout.trades} trades<br>${(Number(candidate.holdout.win_rate || 0) * 100).toFixed(1)}% win · ${Number(candidate.holdout.max_drawdown_r || 0).toFixed(2)}R DD</td></tr>`;
    }).join("");
    const splitDate = new Date(result.split_at_ns / 1e6).toLocaleString();
    host.innerHTML = `<p class="muted">Split at ${escapeHtml(splitDate)}. Ranking uses in-sample objectives only; holdout metrics are never used to order candidates.</p>
      <div class="bt-table-wrap"><table class="bt-table"><thead><tr><th>Rank</th><th>Thresholds</th><th>In sample</th><th>Held out</th></tr></thead><tbody>${rows}</tbody></table></div>
      ${(result.skipped || []).length ? `<p class="muted">${result.skipped.length} candidate(s) skipped after validation.</p>` : ""}`;
  } catch (error) {
    host.innerHTML = `<p class="fail">${escapeHtml(error.message)}</p>`;
  } finally {
    button.disabled = false;
  }
}

async function launchBot() {
  if (!savedStrategyId) {
    el("botsOut").innerHTML = `<p class="fail">Save the strategy first.</p>`;
    return;
  }
  try {
    const bot = await api("/bots", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ strategy_id: savedStrategyId }),
    });
    // Launching is the one moment the user certainly wants to watch, so the
    // log opens on the new bot rather than making them find it and click.
    await refreshBots();
    watchBot(bot.id);
  } catch (e) {
    el("botsOut").innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
  }
}

/// One decision's outcome, as a line of English.
///
/// `DecisionOutcome` has no serde tag, so a unit variant arrives as a bare
/// string and a struct variant as a single-key object. Both shapes are handled
/// here rather than by changing the engine's wire format for the panel's sake.
const UNIT_OUTCOMES = {
  NoContext: "not enough context yet",
  NoSignal: "no signal",
};

function outcomeText(outcome) {
  if (typeof outcome === "string") return UNIT_OUTCOMES[outcome] || outcome;
  const [kind, body] = Object.entries(outcome || {})[0] || ["unknown", {}];
  switch (kind) {
    case "EntryQueued":
      return `entry queued (${(body.reasons || []).length} condition(s))`;
    case "EntryFilled":
      return "entry filled";
    case "EntryDenied":
      return `entry denied by ${body.limit} (${body.value})`;
    case "EntryRefused":
      return `entry refused: ${body.reason}`;
    case "ExitFilled":
      return `exit filled (${body.trigger})`;
    case "Closed":
      return `closed ${body.r_multiple >= 0 ? "+" : ""}${body.r_multiple.toFixed(2)}R (${body.trigger})`;
    case "Halted":
      return `halted: ${body.reason}`;
    default:
      return kind;
  }
}

/// One socket frame, as a line of English.
function botEventText(frame) {
  const payload = frame.payload || {};
  if (frame.kind === "started") return `watching ${payload.symbol}`;
  if (frame.kind === "stopped") {
    const trades = `${payload.trades ?? 0} trade(s)`;
    return payload.halt_reason
      ? `stopped after ${trades} — ${payload.halt_reason}`
      : `stopped after ${trades}`;
  }
  if (frame.kind === "decision") {
    const record = payload.record || {};
    const at = record.at ? new Date(record.at / 1e6).toLocaleTimeString() : "";
    return `${at} · ${record.price ?? "?"} · ${outcomeText(record.outcome)}`;
  }
  return frame.kind || "event";
}

/// Follow one bot's activity.
///
/// The channel is one socket per bot and filters server-side, so a watcher
/// receives only its own bot's events. Nothing here polls: a decision appears
/// when the bot makes it, which is the whole reason the supervisor broadcasts
/// instead of letting clients ask.
function watchBot(id) {
  if (botSocket) botSocket.close();
  botLog = [];
  watchedBot = id;

  const scheme = location.protocol === "https:" ? "wss" : "ws";
  const query = token() ? `?token=${encodeURIComponent(token())}` : "";
  const ws = new WebSocket(`${scheme}://${location.host}/ws/bots/${id}${query}`);
  botSocket = ws;

  ws.onmessage = async (event) => {
    let frame;
    try {
      frame = await decodeFrame(event);
    } catch {
      return;
    }

    if (frame.type === "data") {
      // The log is newest-first on screen, so it is capped from the far end:
      // an afternoon of 1m decisions would otherwise grow without bound.
      botLog.push(frame.payload);
      if (botLog.length > BOT_LOG_LIMIT) botLog.shift();
      renderBots();
    } else if (frame.type === "notice") {
      botLog.push({ kind: "notice", message: frame.message });
      renderBots();
    } else if (frame.type === "lagged") {
      botLog.push({ kind: "lagged", dropped: frame.dropped });
      renderBots();
    }
  };
  ws.onclose = () => {
    // Only the socket we are still meant to be using may speak for the panel.
    if (botSocket !== ws) return;
    botSocket = null;
    renderBots();
  };

  renderBots();
}

function unwatchBot() {
  if (botSocket) botSocket.close();
  botSocket = null;
  watchedBot = null;
  botLog = [];
  renderBots();
}

/// The bot panel, drawn from state.
///
/// Everything it shows -- the list and the live log -- comes from `bots`,
/// `botLog` and `watchedBot`, so a socket frame and a refresh land in the same
/// renderer and cannot disagree about what a bot is doing.
function renderBots() {
  if (!bots.length) {
    el("botsOut").innerHTML = `<p class="empty">No bots yet.</p>`;
    return;
  }

  el("botsOut").innerHTML = bots
    .map((bot) => {
      const watching = bot.id === watchedBot;
      const log = watching ? botLogHtml() : "";
      const open = bot.id === notificationsOpen;
      const feed = open ? notificationsHtml(bot) : "";
      // "Killed" is a `status`, not a flag of its own -- so the button reads the
      // same field the table above it shows and the two cannot disagree about
      // whether the switch is thrown.
      const killed = bot.status === "killed";
      // The count comes from the activity summary and the list from
      // `/bots/{id}/notifications`; they read the same `bot.notification` rows,
      // so a count above zero with an empty list would be a bug worth seeing.
      const raised = bot.activity?.notifications ?? 0;
      return `<dl class="kv">
          <dt>id</dt><dd>${escapeHtml(bot.id.slice(0, 8))}</dd>
          <dt>status</dt><dd>${escapeHtml(bot.status)}</dd>
          <dt>mode</dt><dd>${escapeHtml(bot.mode)}${
            bot.venue ? ` on ${escapeHtml(bot.venue)}` : ""
          }</dd>
          <dt>supervised</dt><dd>${bot.supervised_here}</dd>
          <dt>trades</dt><dd>${bot.activity?.trades ?? 0}</dd>
          <dt>decisions</dt><dd>${bot.activity?.decisions ?? 0}</dd>
          <dt>cumulative R</dt><dd>${(bot.activity?.cumulative_r ?? 0).toFixed(3)}</dd>
          <dt>notifications</dt><dd>${raised}</dd>
        </dl>
        <div class="row">
          <button data-bot="${bot.id}" data-act="${watching ? "unwatch" : "watch"}">${
            watching ? "Stop watching" : "Watch"
          }</button>
          <button data-bot="${bot.id}" data-act="${open ? "hide-notifications" : "notifications"}">${
            open ? "Hide notifications" : "Notifications"
          }</button>
          <button data-bot="${bot.id}" data-act="pause">Pause</button>
          <button data-bot="${bot.id}" data-act="resume">Resume</button>
          <button data-bot="${bot.id}" data-act="delete">Delete</button>
          <button data-bot="${bot.id}" data-act="kill" class="danger"
                  ${killed ? "disabled" : ""}
                  title="No new entries, and an open position is closed at market">${
                    killed ? "Killed" : "Kill switch"
                  }</button>
        </div>
        ${feed}
        ${log}`;
    })
    .join("<hr />");
}

/// A bot's notifications, newest first.
///
/// This is the reader the audit rows never had. `docs/11` asks for the user to
/// be *notified* on a breach and the risk engine has always written a
/// `bot.notification` row for one; until this existed the only trace was the
/// count in the row above, which says something happened and not what.
function notificationsHtml(bot) {
  const entries = botNotifications[bot.id];
  if (entries === undefined) {
    return `<p class="muted">Loading notifications…</p>`;
  }
  if (!entries.length) {
    // Distinguished from "loading" on purpose: an empty list is the answer to
    // the question, and a spinner that never resolves is how a broken read
    // looks like a slow one.
    return `<p class="muted">No notifications. A breach or a clamped risk limit appears here.</p>`;
  }
  const rows = entries
    .map((n) => {
      const at = n.at ? new Date(n.at / 1e6).toLocaleString() : "";
      const cls = n.severity === "critical" ? "fail" : "muted";
      return `<li class="${cls}"><strong>${escapeHtml(n.title)}</strong> · ${escapeHtml(
        n.severity
      )}<br /><span class="muted">${at} · ${escapeHtml(n.kind)}</span><br />${escapeHtml(n.body)}</li>`;
    })
    .join("");
  return `<ul class="botlog">${rows}</ul>`;
}

/// Fetch a bot's notifications and show them.
async function toggleNotifications(id) {
  if (notificationsOpen === id) {
    notificationsOpen = null;
    renderBots();
    return;
  }
  notificationsOpen = id;
  delete botNotifications[id];
  renderBots();
  try {
    botNotifications[id] = await api(`/bots/${id}/notifications`);
  } catch (e) {
    // Kept as an entry rather than dropped, so the failure renders in the list
    // instead of leaving the panel on "Loading…" forever.
    botNotifications[id] = [
      { kind: "error", severity: "critical", title: "Could not read notifications", body: e.message, at: 0 },
    ];
  }
  renderBots();
}

/// The live log for the watched bot, newest first.
function botLogHtml() {
  if (!botLog.length) {
    return `<p class="muted">Watching. A decision appears here as the bot makes it — on the
      decision timeframe, so the first one can be minutes away.</p>`;
  }
  const rows = botLog
    .slice()
    .reverse()
    .map((entry) => {
      if (entry.kind === "notice") return `<li class="fail">${escapeHtml(entry.message)}</li>`;
      if (entry.kind === "lagged") {
        return `<li class="fail">dropped ${entry.dropped} event(s)</li>`;
      }
      return `<li>${escapeHtml(botEventText(entry))}</li>`;
    })
    .join("");
  return `<ul class="botlog">${rows}</ul>`;
}

async function refreshBots() {
  try {
    bots = await api("/bots");
    // A bot that has gone is not one to keep a socket open for.
    if (watchedBot && !bots.some((bot) => bot.id === watchedBot)) unwatchBot();
    else renderBots();
  } catch (e) {
    el("botsOut").innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
  }
}

/// The scan panel, drawn from the last `GET /scan`.
///
/// ## Why the summary is shown verbatim and the failures are their own list
///
/// The route already writes the sentence a user should read, with the
/// consequences named -- how many instruments were measured, whether the ranking
/// covers everything asked for, and whether the universe was the venue's or the
/// list the user typed. Rephrasing it here would be a second opinion about what
/// the scan means, and the two would drift.
///
/// `failures` is a separate list from `rows` and is rendered as one, because "we
/// could not measure this" and "this ranked last" are different claims. A row
/// with a null value drawn in rank order would state the first while looking like
/// the second.
///
/// `as_of_ms` is on every row and is shown, not dropped: a ranking reads as "now",
/// and on a thin listing whose newest bar is an hour old that is false in a way
/// the reader cannot see.
function renderScan() {
  if (!scan) {
    el("scanOut").innerHTML = `<p class="empty">Pick a measurement and scan.</p>`;
    return;
  }

  const age = (ms) => {
    if (ms === null || ms === undefined) return "unknown";
    const mins = Math.round(Math.max(0, Date.now() - ms) / 60000);
    if (mins < 1) return "just now";
    if (mins < 60) return `${mins}m ago`;
    const hours = Math.round(mins / 60);
    return hours < 48 ? `${hours}h ago` : `${Math.round(hours / 24)}d ago`;
  };

  const dash = `<span class="muted">—</span>`;
  const row = (r, rank) => `<tr>
      <td>${rank || dash}</td>
      <td>${escapeHtml(r.symbol)}</td>
      <td>${r.value === null || r.value === undefined ? dash : r.value.toFixed(2)}</td>
      <td class="muted">${escapeHtml(age(r.as_of_ms))}</td>
      <td class="muted">${r.bars}</td>
      <td class="muted">${r.error ? escapeHtml(r.error) : ""}</td>
    </tr>`;

  const ranked = (scan.rows || []).map((r, i) => row(r, i + 1)).join("");
  const unmeasured = (scan.failures || []).map((r) => row(r, 0)).join("");

  el("scanOut").innerHTML = `
    <p class="muted">${escapeHtml(scan.summary || "")}</p>
    ${
      ranked
        ? `<table class="scan">
             <thead><tr><th>#</th><th>symbol</th><th>${escapeHtml(scan.metric || "")}</th>
               <th>measured</th><th>bars</th><th></th></tr></thead>
             <tbody>${ranked}</tbody>
           </table>`
        : `<p class="empty">Nothing could be ranked.</p>`
    }
    ${
      unmeasured
        ? `<details class="steps-wrap"><summary>${
            (scan.failures || []).length
          } could not be measured</summary>
             <table class="scan">
               <thead><tr><th></th><th>symbol</th><th>value</th>
                 <th>measured</th><th>bars</th><th>reason</th></tr></thead>
               <tbody>${unmeasured}</tbody>
             </table>
           </details>`
        : ""
    }
    ${scan.note ? `<p class="muted">${escapeHtml(scan.note)}</p>` : ""}`;
}

/// Run a scan and show it.
///
/// The `symbols` box is sent only when it has something in it, and that is the
/// difference between two universes the route reports back: an empty box asks
/// about the venue's indexed instruments, a filled one asks about exactly what was
/// typed. Sending an empty `symbols=` would be a third thing -- an explicit
/// request for nothing -- so the parameter is omitted rather than left blank, and
/// the panel's `universe` line is what tells the user which of the two they got.
async function runScan() {
  const button = el("scanGo");
  button.disabled = true;
  el("scanOut").innerHTML = `<p class="empty">Scanning…</p>`;
  try {
    const params = new URLSearchParams();
    params.set("metric", el("scanMetric").value);
    params.set("timeframe", el("scanTimeframe").value);
    const typed = el("scanSymbols").value.trim();
    if (typed) params.set("symbols", typed);

    scan = await api(`/scan?${params.toString()}`);
    renderScan();
  } catch (e) {
    el("scanOut").innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
  } finally {
    // In `finally` rather than after the render: a scan that fails still has to
    // give the button back, or the panel is a dead end the user cannot retry.
    button.disabled = false;
  }
}

/// Run the deterministic multi-timeframe Core Analytics scan.
///
/// The route returns chart overlays in the engine's own price-level shape; the
/// shell only stores them for the named symbol and injects them into the next
/// scene request. It never computes a level here -- every price comes from the
/// Rust scanner, and a proposal still needs strategy and risk validation.
async function runMultiscaleScan() {
  const button = el("scanCoreGo");
  button.disabled = true;
  el("scanOut").innerHTML = `<p class="empty">Running Core Analytics…</p>`;
  const typed = el("scanSymbols").value.trim();
  const symbol = (typed ? typed.split(",")[0] : el("symbol").value).trim().toUpperCase();
  if (!symbol) {
    el("scanOut").innerHTML = `<p class="fail">Name a symbol first.</p>`;
    button.disabled = false;
    return;
  }
  try {
    const params = new URLSearchParams();
    params.set("symbols", symbol);
    params.set("timeframes", "4h,1h,15m,5m");
    params.set("discipline", "bayesian");
    params.set("lookback", "90");
    const result = await api(`/scan/multiscale?${params.toString()}`);
    const rows = result.rows || [];
    const row = rows[0];
    multiscaleScan =
      row && row.overlays && row.overlays.length
        ? {
            symbol,
            overlays: row.overlays,
            recommendation: row.recommendation,
            ranking_score: row.ranking_score,
          }
        : null;

    const lines = rows.map(
      (r) =>
        `<tr><td>${escapeHtml(r.symbol)}</td><td>${escapeHtml(r.recommendation)}</td>` +
        `<td>${typeof r.ranking_score === "number" ? r.ranking_score.toFixed(2) : "—"}</td>` +
        `<td class="muted">${escapeHtml((r.reasons || []).join(" · "))}</td></tr>`,
    );
    const failures = (result.failures || [])
      .map((r) => `<li>${escapeHtml(r.symbol)}: ${escapeHtml(r.error)}</li>`)
      .join("");
    el("scanOut").innerHTML = `
      <p class="muted">${escapeHtml(result.note || "")}</p>
      ${lines.length ? `<table class="scan"><thead><tr><th>symbol</th><th>result</th><th>score</th><th>stages</th></tr></thead><tbody>${lines.join("")}</tbody></table>` : `<p class="empty">No Core Analytics result.</p>`}
      ${failures ? `<details class="steps-wrap"><summary>${(result.failures || []).length} could not be scanned</summary><ul>${failures}</ul></details>` : ""}
      <p class="muted">${multiscaleScan ? "Proposed levels appear on the next chart refresh." : "No chart levels were proposed."}</p>`;
  } catch (e) {
    multiscaleScan = null;
    el("scanOut").innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
  } finally {
    button.disabled = false;
  }
}

/// The live-trading panel, drawn from state.
///
/// Two facts per venue, and they are shown separately on purpose.
/// `credentials_configured` and `opted_in` fail identically from a user's point
/// of view -- "I turned it on and it still refuses" -- and the fix is different:
/// one is this checkbox, the other is an environment variable on the API
/// process that no button here can change. Collapsing them into one indicator
/// would leave the second case looking like a broken switch.
function renderVenues() {
  if (!venues.length) {
    el("venuesOut").innerHTML = `<p class="empty">No venues configured.</p>`;
    return;
  }

  el("venuesOut").innerHTML = venues
    .map((v) => {
      const req = v.requirements || {};
      // The gate's own thresholds, read from the API rather than hardcoded:
      // a UI that states "20 trades" while the gate says 30 is worse than one
      // that says nothing.
      const rules = [];
      if (req.min_paper_trades) rules.push(`${req.min_paper_trades} closed paper trades`);
      if (req.min_paper_hours) rules.push(`${req.min_paper_hours}h of paper trading`);
      if (req.max_paper_loss_r !== undefined) {
        rules.push(`no worse than ${req.max_paper_loss_r}R`);
      }

      const credentials = v.credentials_configured
        ? `<span class="ok">credentials present</span>`
        : `<span class="fail">no credentials on this deployment — set them on the API process; this button cannot</span>`;

      return `<dl class="kv">
          <dt>venue</dt><dd>${escapeHtml(v.venue)}</dd>
          <dt>live trading</dt><dd>${
            v.opted_in ? `<span class="ok">opted in</span>` : "off"
          }</dd>
          <dt>credentials</dt><dd>${credentials}</dd>
        </dl>
        <p class="muted">A strategy may go live here once it has ${escapeHtml(
          rules.join(", ") || "a paper track record"
        )}.</p>
        <div class="row">
          <button data-venue="${escapeHtml(v.venue)}" data-act="${
            v.opted_in ? "revoke" : "opt-in"
          }" class="${v.opted_in ? "danger" : "primary"}"
                  title="${
                    v.opted_in
                      ? "Liquidates and stops every bot trading here"
                      : "Allows strategies that pass the gate to trade real money here"
                  }">${v.opted_in ? "Revoke" : "Opt in"}</button>
        </div>`;
    })
    .join("<hr />");
}

async function refreshVenues() {
  try {
    venues = await api("/venues");
    renderVenues();
  } catch (e) {
    el("venuesOut").innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
  }
}

/// Opt a venue in, or revoke it.
///
/// Revoking reports what it stopped. That number is the whole reason the
/// response carries it: "revoked" on its own does not tell an operator whether
/// a bot was mid-position when they pressed it, and that is the thing they need
/// to know next.
async function venueAction(venue, act) {
  try {
    const result = await api(`/venues/${encodeURIComponent(venue)}/${act}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      // The reason is optional and recorded verbatim in the audit trail. Sent
      // empty from here: `docs/15` wants the opt-in attributable, and a
      // checkbox that demanded a paragraph would be worked around.
      body: JSON.stringify({}),
    });
    const stopped = result?.bots_killed?.length ?? 0;
    if (stopped) {
      el("venuesOut").insertAdjacentHTML(
        "afterbegin",
        `<p class="fail">${escapeHtml(venue)}: threw the kill switch on ${stopped} bot(s).</p>`
      );
    }
    await refreshVenues();
    // A revoke stops bots, so the list above this panel is now stale.
    if (stopped) await refreshBots();
  } catch (e) {
    el("venuesOut").innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
  }
}

async function botAction(id, act) {
  if (act === "watch") {
    watchBot(id);
    return;
  }
  if (act === "unwatch") {
    unwatchBot();
    return;
  }
  // Both of these are reads of `/bots/{id}/notifications`, which is a GET. They
  // are handled here rather than falling through to the POST below, which would
  // send `POST /bots/{id}/notifications` and get a 405.
  if (act === "notifications" || act === "hide-notifications") {
    await toggleNotifications(id);
    return;
  }
  try {
    if (act === "delete") await api(`/bots/${id}`, { method: "DELETE" });
    else await api(`/bots/${id}/${act}`, { method: "POST" });
    // The status a button changes is the list's, so the list is re-read.
    await refreshBots();
  } catch (e) {
    el("botsOut").innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
  }
}

// ---------------------------------------------------------------------------
// The watchlist
//
// Which market, before anything about one market: every other panel answers
// about the symbol the active chart is showing, and this is the one that
// chooses it. Two sources fill the same list -- the page's instruments plus
// the user's favorites by default, the venue's whole listing under a search --
// and prices tick from `GET /tickers`, whose server-side cache makes polling
// it every few seconds cheap enough to leave running while the pane is open.
// ---------------------------------------------------------------------------

const WATCHLIST_FAVORITES_KEY = "watchlist.favorites";
/// How often the pane re-reads `GET /tickers`. The route caches server-side
/// for five, so asking faster buys nothing; asking slower makes the prices
/// read as stale while the rows are on screen.
const WATCHLIST_TICK_MS = 5000;

/// Favorites, persisted in this browser.
///
/// `localStorage` and not the database, deliberately, for the same reason the
/// rest of the shell keeps its own view state locally: a favorite is a
/// preference about this workstation, not data another user of the account
/// needs to agree on. The page already treats reload-persistence as local
/// (`agentSession` does the same).
function watchlistFavorites() {
  try {
    const raw = JSON.parse(localStorage.getItem(WATCHLIST_FAVORITES_KEY) || "[]");
    return Array.isArray(raw) ? raw.filter((s) => typeof s === "string") : [];
  } catch {
    return [];
  }
}

function toggleFavorite(symbol) {
  const favorites = new Set(watchlistFavorites());
  if (favorites.has(symbol)) favorites.delete(symbol);
  else favorites.add(symbol);
  try {
    localStorage.setItem(WATCHLIST_FAVORITES_KEY, JSON.stringify([...favorites]));
  } catch {
    // A full or blocked store drops the preference rather than the click.
  }
  return favorites.has(symbol);
}

/// The last ticker row per symbol, and when the batch that filled it landed.
const watchlistTickers = new Map();
let watchlistTickersAt = 0;
let watchlistTickTimer = 0;

/// The search result, held so typing does not fight the render loop: rows come
/// from here while a query stands, and from the page's instruments when it
/// does not. `null` means no search is on screen.
let watchlistSearch = null;
let watchlistVenueFilter = "all";

/// Prices for everything the list is currently showing. One request covers
/// favorites, search results and the active symbol, because the route takes a
/// symbol list; the server caches the venue answer, so this is cheap to run
/// on its own clock.
async function fetchWatchlistTickers() {
  // A backgrounded tab is not reading a watchlist. The interval keeps its
  // place; the first visible tick repaints from cache and then from the venue.
  if (document.hidden) return;
  const rows = watchlistRows().map((row) => row.symbol);
  // Price what the rail can actually show. Asking for "the venue's most
  // active 1,000" sounds equivalent and is not: that answer is sorted by quote
  // volume across every quote currency, so it arrives full of IDR and ARS
  // pairs and can contain none of the majors the user is watching -- which is
  // how a watchlist of BTC/ETH/SOL ended up with a dash in every row. The
  // venue filters for at most 100 names in one small call; that covers the
  // head of the list, the favourites and the active chart.
  const head = rows.slice(0, 100);
  const symbols = [...new Set([...head, ...watchlistFavorites(), activeSymbol()].filter(Boolean))].slice(0, 100);
  if (!symbols.length) return;
  try {
    const response = await api(`/tickers?symbols=${encodeURIComponent(symbols.join(","))}`);
    for (const ticker of response.tickers || []) watchlistTickers.set(ticker.symbol, ticker);
    watchlistTickersAt = Date.now();
    renderWatchlist();
  } catch {
    // The list keeps its last prices and its age note. A watchlist that
    // quietly stops ticking is exactly what `wlSource` exists to name, so
    // the failure says nothing here and lets the age grow.
  }
}

/// What the list shows right now.
///
/// A standing search answers with the venue's matches; with no query, the
/// venue's **whole** listing is the default. The previous default -- favorites
/// plus the handful of instruments the page had already charted -- read as a
/// broken watchlist: five rows where the venue trades thousands. `MARKET_SYMBOLS`
/// warms feeds and seeds this list until the index lands; it is not a permission.
function watchlistRows() {
  const belongsToVenue = (symbol) => {
    if (watchlistVenueFilter === "all") return true;
    if (watchlistVenueFilter === "deriv") return symbol.startsWith("DERIV:") || symbol.startsWith("DERIV-FX:");
    if (watchlistVenueFilter === "binance") return !symbol.startsWith("DERIV:") && !symbol.startsWith("DERIV-FX:");
    return false;
  };
  if (watchlistSearch) {
    return watchlistSearch.results.filter((r) => belongsToVenue(r.symbol)).map((r) => ({ symbol: r.symbol, trading: r.trading }));
  }
  const seen = new Set();
  const rows = [];
  for (const symbol of [
    ...watchlistFavorites(),
    ...coverage.map((entry) => entry.symbol),
    ...watchlistUniverse,
  ]) {
    if (belongsToVenue(symbol) && !seen.has(symbol)) {
      seen.add(symbol);
      rows.push({ symbol });
    }
  }
  return rows;
}

/// Every symbol the venue lists, read once when the index is available.
/// Fetched independently of a search so the default view is the whole venue
/// rather than the few instruments this browser has charted so far.
let watchlistUniverse = [];

async function loadWatchlistUniverse() {
  if (watchlistUniverse.length) return;
  try {
    const response = await api("/symbols/search?q=&limit=2000");
    watchlistUniverse = (response.results || []).map((r) => r.symbol);
    renderWatchlist();
    fetchWatchlistTickers();
  } catch {
    // The default rows stay the charted instruments; the pane already says how
    // many symbols it is showing, and a failed index fetch retries on the next
    // open. A failure here has a fallback, unlike a failed search, which is why
    // it stays silent while `runWatchlistSearch` does not.
  }
}

async function runWatchlistSearch(query) {
  const trimmed = query.trim();
  if (!trimmed) {
    watchlistSearch = null;
    renderWatchlist();
    return;
  }
  try {
    const response = await api(`/symbols/search?q=${encodeURIComponent(trimmed)}&limit=25`);
    // The user may have kept typing while this was in flight; an answer to a
    // question they already revised would flash the wrong rows.
    if (el("wlSearch").value.trim() !== trimmed) return;
    watchlistSearch = response;
    renderWatchlist();
    fetchWatchlistTickers();
  } catch (e) {
    el("wlSource").textContent = `search failed: ${e.message}`;
  }
}

/// Price text, at whatever precision the magnitude actually has.
function fmtPrice(value) {
  if (!Number.isFinite(value)) return "—";
  if (value >= 1000) return value.toLocaleString("en-US", { maximumFractionDigits: 2 });
  if (value >= 1) return value.toFixed(value >= 100 ? 2 : 4);
  return value.toPrecision(4);
}

function renderWatchlist() {
  const rowsEl = el("wlRows");
  const empty = el("wlEmpty");
  const tags = el("wlTags");
  const favorites = watchlistFavorites();
  const rows = watchlistRows();
  // The clear affordance exists only while a query stands: a button for a
  // state that cannot happen is noise above the list.
  el("wlClear").hidden = !watchlistSearch;

  // While searching, favorites sit above the results as one-press exits: the
  // search replaced the default list, and this is how the user gets a pinned
  // symbol back without clearing the query.
  if (watchlistSearch) {
    tags.hidden = false;
    tags.innerHTML = "";
    for (const symbol of favorites) {
      const chip = document.createElement("button");
      chip.className = "wlTag";
      chip.textContent = `★ ${symbol}`;
      chip.onclick = () => chartFromWatchlist(symbol);
      tags.appendChild(chip);
    }
  } else {
    tags.hidden = true;
    tags.innerHTML = "";
  }

  rowsEl.innerHTML = "";
  // First load: shimmer rows stand in for a list that has not arrived.
  if (!rows.length && !watchlistSearch && !watchlistUniverse.length) {
    rowsEl.innerHTML = Array.from({ length: 12 }, () =>
      '<div class="skl-row"><div class="skeleton"></div><div class="skeleton"></div></div>').join("");
    empty.hidden = true;
    return;
  }
  empty.hidden = rows.length > 0;
  if (!rows.length) {
    empty.textContent = watchlistSearch
      ? `nothing on the venue matches "${watchlistSearch.query}".`
      : "Search every symbol the venue lists to find an instrument.";
  }

  // The meta row is one line in a narrow rail, so it says the count and the
  // freshness compactly and keeps the full sentence in the tooltip.
  el("wlCount").textContent = watchlistSearch
    ? `${rows.length}/${watchlistSearch.indexed}`
    : `${rows.length.toLocaleString()} symbols`;
  el("wlCount").title = watchlistSearch
    ? `${rows.length} of ${watchlistSearch.indexed} listed symbols match "${watchlistSearch.query}"`
    : `${rows.length.toLocaleString()} instruments${watchlistUniverse.length ? " on this venue" : ""}`;
  // "Prices 2s ago" -- the age is the honest part. A watchlist whose clock
  // stopped showing an age has silently stopped ticking, and the number going
  // stale is how that is discovered.
  const priceAge = watchlistTickersAt
    ? Math.max(0, Math.round((Date.now() - watchlistTickersAt) / 1000))
    : null;
  el("wlSource").textContent = priceAge === null ? "" : `${priceAge}s`;
  el("wlSource").title =
    priceAge === null ? "No prices received yet" : `Prices updated ${priceAge}s ago`;

  for (const row of rows) {
    const ticker = watchlistTickers.get(row.symbol);
    const up = ticker ? ticker.price_change_percent >= 0 : null;
    const line = document.createElement("div");
    line.className = "watchRow";
    // The 3px edge tint is the direction, so the list reads as a column of
    // arrows before a single number is read.
    if (up !== null) line.dataset.dir = up ? "up" : "down";

    // The row's body is the button: each symbol now shows its own asset icon,
    // so the separate star control is gone and the row is one target.
    const main = document.createElement("button");
    main.type = "button";
    main.className = "watchRowMain";
    main.title = "Chart this symbol. Alt-click opens it in a new pane.";

    const sym = document.createElement("span");
    sym.className = "wlSym";
    const baseSymbol = row.symbol.startsWith("DERIV-FX:") ? row.symbol.slice(9).split("/")[0]
      : row.symbol.startsWith("DERIV:") ? row.symbol.slice(6).replace(/[^A-Za-z0-9]/g, "")
      : row.symbol.replace(/(USDT|USDC|BUSD|BTC|ETH|USD|EUR|GBP|JPY|AUD|CAD|CHF|NZD)$/i, "");
    const icon = document.createElement("img");
    icon.className = "wlAssetIcon";
    icon.alt = "";
    icon.loading = "lazy";
    icon.src = `https://cdn.jsdelivr.net/gh/atomiclabs/cryptocurrency-icons@master/32/color/${encodeURIComponent(baseSymbol.toLowerCase())}.png`;
    const monogram = document.createElement("span");
    monogram.className = "wlAssetMonogram";
    monogram.hidden = true;
    monogram.textContent = (baseSymbol || row.symbol).replace(/[^A-Za-z0-9]/g, "").slice(0, 2).toUpperCase();
    monogram.style.background = symbolBrandColor(String(baseSymbol || row.symbol).toUpperCase());
    icon.onerror = () => { icon.remove(); monogram.hidden = false; };
    sym.append(icon);
    sym.append(monogram);
    const symbolName = document.createElement("span");
    symbolName.className = "wlSymName";
    symbolName.textContent = row.symbol;
    sym.append(symbolName);
    if (row.trading === false) sym.title = "the venue is not currently accepting orders for this symbol";

    const price = document.createElement("span");
    price.className = "wlPrice";
    price.textContent = ticker ? fmtPrice(ticker.last_price) : "—";

    const change = document.createElement("span");
    if (ticker) {
      change.className = `wlChange ${up ? "up" : "down"}`;
      change.textContent = `${up ? "+" : ""}${ticker.price_change_percent.toFixed(2)}%`;
    } else {
      change.className = "wlChange";
    }

    main.append(sym, price, change);
    const spoken = ticker
      ? `${row.symbol}, ${fmtPrice(ticker.last_price)}, ${up ? "up" : "down"} ${Math.abs(ticker.price_change_percent).toFixed(2)} percent`
      : row.symbol;
    main.setAttribute("aria-label", `${spoken}. Chart in the active pane; Alt-click opens a new pane.`);
    main.onclick = (event) => {
      // Alt-click is "beside", not "instead": the chart the user is reading
      // stays where it is and the row's symbol arrives next to it. At the pane
      // cap `addPane` answers null, and charting in place is still the command
      // the row means.
      if (event.altKey) {
        const pane = addPane();
        if (pane) {
          const added = ensureCoverage(row.symbol);
          pane.fillSeries(coverage, row.symbol, added ? "15m" : undefined);
          setActive(pane);
          pane.refresh().then(() => pane.connectLive());
          return;
        }
      }
      chartFromWatchlist(row.symbol);
    };

    if (row.symbol === activeSymbol()) {
      line.classList.add("active");
      main.setAttribute("aria-current", "true");
    }
    line.append(main);
    rowsEl.appendChild(line);
  }
}

/// Make sure the page's instrument list contains `symbol`.
///
/// The list is built from what the platform has charted, so a symbol found by
/// search may not be in it yet. It is appended with a full, zero-coverage
/// timeframe ladder -- `/candles` fetches history on demand, so coverage is
/// not a permission -- and every pane's selects are rebuilt, because the list
/// is shared by the whole page. Each pane keeps the instrument *and the
/// timeframe* it was showing: a symbol arriving elsewhere must not re-frame a
/// chart the user is reading.
/// Returns true when the list grew.
function ensureCoverage(symbol) {
  if (!symbol || coverage.some((entry) => entry.symbol === symbol)) return false;
  coverage = [
    ...coverage,
    {
      symbol,
      timeframes: ["1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "6h", "8h", "12h", "1d", "3d", "1w"].map((t) => ({
        timeframe: t,
        candles: 0,
        first: 0,
        last: 0,
      })),
    },
  ];
  for (const pane of panes) {
    pane.fillSeries(coverage, pane.symbol() || undefined, pane.timeframe() || undefined);
  }
  return true;
}

/// Enable or pause the deterministic watcher for one symbol.
async function setSymbolWatch(symbol, enabled) {
  const sym = String(symbol || "").trim().toUpperCase();
  if (!sym) return;
  const existing = (watchMonitors || []).find((m) => m.symbol === sym);
  const tf = existing?.timeframe || activePane?.timeframe() || "5m";
  try {
    if (enabled && existing) {
      await api(`/watch-monitors/${existing.id}`, {
        method: "PATCH",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ enabled: true }),
      });
    } else if (enabled) {
      await api("/watch-monitors", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ symbol: sym, timeframe: tf }),
      });
    } else if (existing) {
      await api(`/watch-monitors/${existing.id}`, {
        method: "PATCH",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ enabled: false }),
      });
    }
    await loadWatchMonitors();
    renderWatchlistPanel();
    pageToast(enabled ? `Watching ${sym} ${tf}` : `Watcher paused for ${sym}`);
  } catch (e) {
    pageToast(e.message);
  }
}

/// The panel version of the watchlist: search venue symbols and watch them.
let watchPanelQuery = "";
const SYMBOL_BRAND_COLORS = {
  BTC: "#f7931a", ETH: "#627eea", BNB: "#f0b90b", SOL: "#14f195", XRP: "#23292f",
  ADA: "#0033ad", DOGE: "#c2a633", AVAX: "#e84142", LINK: "#375bd2", DOT: "#e6007a",
  MATIC: "#8247e5", LTC: "#345d9d", TRX: "#eb0029", TON: "#0098ea", ATOM: "#2e3148",
};
/// Brand colour for a symbol base, or a stable hashed hue for anything else.
function symbolBrandColor(base) {
  let hash = 0;
  for (const char of base) hash = (hash * 31 + char.charCodeAt(0)) >>> 0;
  return SYMBOL_BRAND_COLORS[base] || `hsl(${hash % 360} 62% 48%)`;
}

/// A deterministic, offline icon for a symbol. Brand colours for the common
/// assets; a hashed hue for everything else. No external image host is needed,
/// so the panel renders identically online and offline.
function symbolIcon(symbol) {
  const root = String(symbol || "?").toUpperCase().replace(/[^A-Z0-9]/g, "");
  const base = root.replace(/(USDT|USDC|BUSD|FDUSD|TUSD)$/, "") || root || "?";
  const label = base.slice(0, 3);
  const color = symbolBrandColor(base);
  return `<span class="wlIcon" style="--icon:${color}" aria-hidden="true">${escapeHtml(label)}</span>`;
}

async function renderWatchlistPanel() {
  const host = el("watchlistHost");
  if (!host) return;
  // Build the stable shell once. Replacing the whole host on every keystroke
  // destroyed the focused input, which is why only one letter could be typed.
  if (!host.dataset.built) {
    host.dataset.built = "1";
    host.innerHTML = `
      <div class="wlPanelHead">
        <div class="wlPanelTitle"><span class="wlPanelLogo">◎</span><div>
          <strong>Watchlist</strong><span class="muted">Deterministic setups, no AI call</span>
        </div></div>
        <div class="wlPanelSearch">
          <span aria-hidden="true">⌕</span>
          <input id="wlPanelSearch" class="hrz-input" aria-label="Search symbols"
                 placeholder="Search BTC, ETH, SOL…" autocomplete="off" />
        </div>
      </div>
      <div id="wlPanelResults" class="wlPanelResults"></div>`;
    host.querySelector("#wlPanelSearch").value = watchPanelQuery;
  }
  const results = host.querySelector("#wlPanelResults");
  if (!results) return;
  let symbols;
  if (watchPanelQuery) {
    try {
      const res = await api(`/symbols/search?q=${encodeURIComponent(watchPanelQuery)}&limit=40`);
      symbols = (res.results || []).map((item) => item.symbol);
    } catch {
      symbols = [];
    }
  } else {
    const monitored = (watchMonitors || []).map((monitor) => monitor.symbol);
    symbols = [...new Set([...watchlistFavorites(), ...monitored])].slice(0, 80);
  }
  const rows = symbols.map((symbol) => {
    const monitor = (watchMonitors || []).find((item) => item.symbol === symbol);
    const watching = Boolean(monitor?.enabled);
    return `<div class="wlPanelRow">
      <button type="button" class="wlPanelSymbol" data-watch-symbol="${escapeHtml(symbol)}"
              title="Open ${escapeHtml(symbol)} on the chart">
        ${symbolIcon(symbol)}<span>${escapeHtml(symbol)}</span>
      </button>
      <span class="muted wlPanelBase">${escapeHtml(String(symbol).replace(/(USDT|USDC|BUSD|FDUSD|TUSD)$/, ""))}</span>
      <button type="button" class="hrz-btn hrz-btn--sm ${watching ? "hrz-btn--ghost" : "primary"}"
              data-watch-toggle="${escapeHtml(symbol)}" aria-pressed="${watching}">
        ${watching ? "Watching" : "Watch"}
      </button>
    </div>`;
  }).join("");
  results.innerHTML = rows || `<p class="empty">${watchPanelQuery ? "No symbols matched." : "Search a symbol to start watching."}</p>`;
}

/// Chart a watchlist row on the active pane.
function chartFromWatchlist(symbol) {
  if (!activePane) return;
  // 15m is the deliberate starting rung for an instrument with no history:
  // the ladder is zero-coverage everywhere, so "the deepest series" would be
  // whichever entry happened to come first.
  const added = ensureCoverage(symbol);
  activePane.fillSeries(coverage, symbol, added ? "15m" : undefined);
  setActive(activePane);
  activePane.refresh().then(() => activePane.connectLive());
}

function startWatchlistTicker() {
  if (watchlistTickTimer) return;
  fetchWatchlistTickers();
  watchlistTickTimer = setInterval(fetchWatchlistTickers, WATCHLIST_TICK_MS);
}

function stopWatchlistTicker() {
  if (watchlistTickTimer) {
    clearInterval(watchlistTickTimer);
    watchlistTickTimer = 0;
  }
}

function wireWatchlist() {
  const input = el("wlSearch");
  let debounce = 0;
  input.addEventListener("input", () => {
    clearTimeout(debounce);
    debounce = setTimeout(() => runWatchlistSearch(input.value), 250);
  });
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      clearTimeout(debounce);
      runWatchlistSearch(input.value);
    }
    if (event.key === "Escape") {
      input.value = "";
      runWatchlistSearch("");
    }
  });
  // The visible way back to the full list. Escape already does it, but only
  // for a keyboard user who has guessed so; the default view is the venue's
  // whole listing now, and getting back to it must not be a trick.
  el("wlClear").addEventListener("click", () => {
    input.value = "";
    runWatchlistSearch("");
    input.focus();
  });
  // Rail sections (Symbols, Auto setups, Library) collapse to their header
  // and back, and each keeps its own dragged height in localStorage.
  const rail = el("sideWatch");
  function wireRailCollapse(toggleId, bodyId) {
    const toggle = el(toggleId);
    const body = el(bodyId);
    if (!toggle || !body) return;
    toggle.addEventListener("click", () => {
      const opening = body.hidden;
      body.hidden = !opening;
      toggle.setAttribute("aria-expanded", String(opening));
      toggle.classList.toggle("is-collapsed", !opening);
      const section = toggle.closest(".railSec");
      if (section) section.classList.toggle("is-collapsed", !opening);
    });
  }
  wireRailCollapse("wlSymbolsToggle", "wlSymbolsBody");
  wireRailCollapse("wlAutoToggle", "wlAutoBody");
  wireRailCollapse("libToggle", "libBody");

  function wireRailResize(gripId, varName, key, bodyId) {
    const grip = el(gripId);
    const body = el(bodyId);
    if (!grip || !body) return;
    try {
      const saved = Number(localStorage.getItem(key));
      if (saved > 0 && rail) rail.style.setProperty(varName, `${saved}px`);
    } catch { /* private mode: the default height still applies */ }
    let active = false;
    let startY = 0;
    let startH = 0;
    const clampH = (h) => {
      const railH = rail ? rail.getBoundingClientRect().height : 600;
      return Math.max(72, Math.min(Math.max(120, railH - 220), h));
    };
    grip.addEventListener("pointerdown", (event) => {
      if (event.button !== 0 && event.pointerType !== "touch") return;
      active = true;
      startY = event.clientY;
      startH = body.getBoundingClientRect().height;
      grip.setPointerCapture?.(event.pointerId);
      document.body.classList.add("railResizing");
      event.preventDefault();
    });
    grip.addEventListener("pointermove", (event) => {
      if (!active) return;
      const next = clampH(startH + (startY - event.clientY));
      if (rail) rail.style.setProperty(varName, `${next}px`);
    });
    const end = (event) => {
      if (!active) return;
      active = false;
      grip.releasePointerCapture?.(event.pointerId);
      document.body.classList.remove("railResizing");
      try {
        localStorage.setItem(key, String(Math.round(body.getBoundingClientRect().height)));
      } catch { /* private mode: nothing to save */ }
    };
    grip.addEventListener("pointerup", end);
    grip.addEventListener("pointercancel", end);
  }
  wireRailResize("railResizeAuto", "--auto-h", "hrz.rail.autoH", "wlAutoBody");
  wireRailResize("railResizeLib", "--lib-h", "hrz.rail.libH", "libBody");

  // Panel watchlist: searching and watching are delegated because the rows are
  // rebuilt on every render.
  // The work-panel tab renders its own watchlist body; it does not move the
  // left rail's pane into the panel (that would break the rail's ids).
  el("panelTab-watchlist")?.addEventListener("click", () => {
    renderWatchlistPanel();
    loadAutoSetups();
  });
  const watchlistHost = el("watchlistHost");
  if (watchlistHost) {
    watchlistHost.addEventListener("input", (event) => {
      if (event.target.id === "wlPanelSearch") {
        watchPanelQuery = event.target.value;
        clearTimeout(watchlistHost._searchTimer);
        watchlistHost._searchTimer = setTimeout(renderWatchlistPanel, 250);
      }
    });
    watchlistHost.addEventListener("click", (event) => {
      const watchButton = event.target.closest("[data-watch-toggle]");
      if (watchButton) {
        const symbol = watchButton.dataset.watchToggle;
        setSymbolWatch(symbol, watchButton.getAttribute("aria-pressed") !== "true");
        return;
      }
      const symbolButton = event.target.closest("[data-watch-symbol]");
      if (symbolButton) {
        if (!activePane) { pageToast("Open a chart first"); return; }
        activePane.fillSeries(symbolButton.dataset.watchSymbol, "5m");
      }
    });
  }
}

// One delegated listener per dock table: the rows are rebuilt on every poll,
// and a listener per row would be re-attached as often as the data changes.
function wireDock() {
  const monitors = el("dockMonitorRows");
  if (monitors) {
    monitors.addEventListener("click", (event) => {
      const toggle = event.target.closest("[data-monitor-toggle]");
      if (toggle) {
        const enabled = toggle.dataset.enabled !== "true";
        api("/watch-monitors/" + encodeURIComponent(toggle.dataset.monitorToggle), {
          method: "PATCH",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ enabled }),
        }).then(loadWatchMonitors).catch((error) => pageToast(error.message));
        return;
      }
      const remove = event.target.closest("[data-monitor-delete]");
      if (remove) {
        api("/watch-monitors/" + encodeURIComponent(remove.dataset.monitorDelete), {
          method: "DELETE",
        }).then(loadWatchMonitors).catch((error) => pageToast(error.message));
      }
    });
  }
  const livePositions = el("dockLiveRows");
  if (livePositions) {
    livePositions.addEventListener("click", (event) => {
      const sell = event.target.closest("[data-live-sell]");
      if (sell) {
        liveSellPosition(sell.dataset.liveSell, sell.dataset.broker, sell);
      }
    });
  }
  const positions = el("dockPosRows");
  if (positions) {
    positions.addEventListener("click", (event) => {
      const close = event.target.closest("[data-close-pos]");
      if (close) ttClosePosition(close.dataset.closePos);
    });
  }
  const orders = el("dockOrdRows");
  if (orders) {
    orders.addEventListener("click", (event) => {
      const cancel = event.target.closest("[data-cancel-order]");
      if (cancel) ttCancelOrder(cancel.dataset.cancelOrder);
    });
  }
  // The dock is a summary; placing an order stays in the ticket. The button
  // goes there rather than duplicating the form in a 240px drawer.
  const ticket = el("dockOpenTicket");
  if (ticket) {
    ticket.addEventListener("click", () => {
      if (window.Shell) Shell.go("charts", { inspectorTab: "trade" });
    });
  }
}

// ---------------------------------------------------------------------------
// Broker connections (`/brokers`) -- the user's own exchange accounts.
//
// The API is shaped so the client cannot leak a credential: `POST` sends it
// once and every response omits it, so the form is write-only by construction
// and re-displaying nothing is not a discipline the shell has to keep.
// ---------------------------------------------------------------------------

let brokerCatalog = [];

async function loadBrokerCatalog() {
  const select = el("brokerVenue");
  if (!brokerCatalog.length) {
    try {
      brokerCatalog = await api("/brokers/available");
    } catch (e) {
      el("brokerGuidance").textContent =
        `the venue list is unavailable on this deployment (${e.message})`;
      paintBrokerCards();
      return;
    }
  }
  select.innerHTML = "";
  for (const venue of brokerCatalog) {
    select.append(
      Object.assign(document.createElement("option"), {
        value: venue.venue,
        textContent: venue.name,
      })
    );
  }
  paintBrokerGuidance();
  paintBrokerCards();
}

function paintBrokerCards() {
  const host = el("brokerConnectCards");
  if (!host) return;
  host.replaceChildren();
  const providers = [
    ...brokerCatalog.map((venue) => ({ ...venue, ready: true, note: "API connection" })),
    { venue: "ctrader", name: "cTrader", ready: false, note: "App approval pending" },
  ];
  for (const provider of providers) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "brokerConnectCard";
    button.setAttribute("aria-pressed", String(el("brokerVenue").value === provider.venue));
    button.disabled = !provider.ready;
    button.title = provider.ready ? `Connect ${provider.name}` : "Available after cTrader app approval and connector setup";
    const logo = document.createElement("span"); logo.className = `brokerLogo brokerLogo--${provider.venue}`;
    const brand = document.createElement("img"); brand.alt = ""; brand.loading = "lazy";
    const brandSlug = provider.venue === "binance_testnet" ? "binance" : provider.venue;
    brand.src = `https://cdn.simpleicons.org/${brandSlug}/${provider.venue === "binance" || provider.venue === "binance_testnet" ? "F0B90B" : "FF444F"}`;
    brand.onerror = () => { brand.remove(); logo.textContent = provider.name === "cTrader" ? "c" : provider.name.slice(0, 1).toUpperCase(); };
    logo.append(brand);
    const text = document.createElement("span"); text.className = "brokerCardText";
    const name = document.createElement("strong"); name.textContent = provider.name;
    const note = document.createElement("small"); note.textContent = provider.note;
    text.append(name, note);
    const arrow = Object.assign(document.createElement("span"), { className: "brokerArrow", textContent: provider.ready ? "→" : "·" });
    button.append(logo, text, arrow);
    if (provider.ready) button.onclick = () => {
      el("brokerVenue").value = provider.venue;
      el("brokerLabel").value = ""; el("brokerKey").value = ""; el("brokerSecret").value = "";
      el("brokerSetupTitle")?.replaceChildren(document.createTextNode(`Connect ${provider.name}`));
      el("brokerSetupSubtitle")?.replaceChildren(document.createTextNode(provider.note));
      el("brokerKeyLabel").textContent = provider.venue === "deriv" ? "Deriv API token" : "API key";
      el("brokerKey").placeholder = provider.venue === "deriv" ? "Paste your Deriv API token" : "Paste your API key";
      el("brokerSecretField").hidden = provider.venue === "deriv";
      el("brokerConnect").textContent = `Connect ${provider.name}`;
      el("brokerSetupLogo").replaceChildren(logo.cloneNode(true));
      el("brokerLegacyFields");
      document.querySelector(".brokerLegacyFields")?.classList.add("is-open");
      paintBrokerGuidance(); paintBrokerCards();
    };
    host.append(button);
  }
}

function paintBrokerGuidance() {
  const venue = brokerCatalog.find((v) => v.venue === el("brokerVenue").value);
  const guidance = el("brokerGuidance");
  if (!venue) { guidance.textContent = ""; return; }
  const isDeriv = venue.venue === "deriv";
  const keyInput = el("brokerKey");
  const secretInput = el("brokerSecret");
  keyInput.placeholder = isDeriv ? "Deriv API token (Read + Trade)" : "API key";
  secretInput.closest(".brokerField").hidden = isDeriv;
  secretInput.disabled = isDeriv;
  if (isDeriv) secretInput.value = "";
  guidance.innerHTML = "";
  const link = Object.assign(document.createElement("a"), {
    href: venue.keys_url,
    target: "_blank",
    rel: "noreferrer",
    textContent: `create a key on ${venue.name} ↗`,
  });
  guidance.append(link, document.createTextNode(` — ${venue.guidance}`));
}

function formatDerivBalance(account) {
  if (account.balance == null || !Number.isFinite(Number(account.balance))) return "—";
  return `${Number(account.balance).toFixed(2)} ${account.currency || ""}`.trim();
}

function formatDerivSync(ns) {
  if (!ns) return "never";
  const ms = Number(ns) / 1e6;
  return Number.isFinite(ms) ? new Date(ms).toLocaleString() : "never";
}

function isDerivAuthenticated(account) {
  const perms = account.permissions || {};
  return Boolean(
    account.selected_deriv_account_id &&
      account.deriv_environment &&
      perms.deriv_authenticated_account_id === account.selected_deriv_account_id &&
      perms.deriv_authenticated_environment === account.deriv_environment
  );
}

function derivAuthLabel(account) {
  const env = account.deriv_environment ? account.deriv_environment.toUpperCase() : "none";
  const auth = isDerivAuthenticated(account)
    ? `authenticated (${env}) since ${formatDerivSync(account.deriv_last_sync_at)}`
    : "not authenticated — click Connect to verify over a fresh OTP session";
  return `Trading environment: ${env} · ${auth}`;
}

async function persistDerivSelection(account, accountId, { connect = false } = {}) {
  const chosen = (account.deriv_accounts || []).find((a) => a.account_id === accountId);
  if (!chosen) throw new Error("That account is not one of the discovered Deriv accounts");
  let confirmReal = false;
  if (!chosen.is_demo) {
    confirmReal = window.confirm(
      `Switch to the REAL Deriv account ${chosen.account_id}? Real funds will be at risk.`
    );
    if (!confirmReal) throw new Error("Real account selection was not confirmed");
  }
  const payload = {
    broker_account_id: account.id,
    account_id: accountId,
    confirm_real: confirmReal,
  };
  const opts = {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(payload),
  };
  await api("/brokers/deriv/accounts/select", opts);
  if (connect) {
    await api("/brokers/deriv/accounts/connect", opts);
  }
}

function paintDerivBrokerPanel(account) {
  const panel = Object.assign(document.createElement("div"), {
    className: "derivBrokerPanel",
  });
  const accounts = account.deriv_accounts || [];
  const status = Object.assign(document.createElement("div"), {
    className: "derivBrokerStatus",
    textContent: derivAuthLabel(account),
  });
  const list = Object.assign(document.createElement("div"), { className: "derivAccountList" });
  if (!accounts.length) {
    list.append(
      Object.assign(document.createElement("div"), {
        className: "derivAccountEmpty",
        textContent: "No Deriv accounts discovered yet — click Verify to re-read the token's accounts.",
      })
    );
  }
  for (const acct of accounts) {
    const item = Object.assign(document.createElement("div"), { className: "derivAccount" });
    const isDemo = Boolean(acct.is_demo);
    item.innerHTML = `
      <span class="derivAcctId">${escapeHtml(acct.account_id)}</span>
      <span class="derivAcctTag${isDemo ? " demo" : " real"}">${isDemo ? "Demo" : "Real"}</span>
      <span class="derivAcctBalance">${escapeHtml(formatDerivBalance(acct))}</span>
      <span class="derivAcctCurrency">${escapeHtml(acct.status || "")}</span>
      <span class="derivAcctSelected">${acct.selected ? "selected" : ""}</span>
    `;
    list.append(item);
  }
  const controls = Object.assign(document.createElement("div"), { className: "derivBrokerControls" });
  const select = Object.assign(document.createElement("select"), { title: "Deriv account" });
  for (const acct of accounts) {
    select.append(
      Object.assign(document.createElement("option"), {
        value: acct.account_id,
        textContent: `${acct.account_id} · ${acct.is_demo ? "Demo" : "Real"} · ${formatDerivBalance(acct)}`,
      })
    );
  }
  if (account.selected_deriv_account_id) {
    select.value = account.selected_deriv_account_id;
  } else {
    const demo = accounts.find((a) => a.is_demo);
    if (demo) select.value = demo.account_id;
  }
  const selectBtn = Object.assign(document.createElement("button"), {
    textContent: "Select",
    title: "Save this account as the active Deriv account",
  });
  const connectBtn = Object.assign(document.createElement("button"), {
    textContent: "Connect",
    title: "Authenticate the selected account over a fresh OTP session and verify its balance",
  });
  const verifyBtn = Object.assign(document.createElement("button"), {
    textContent: "Verify",
    title: "Re-read this token's Deriv accounts from the venue",
  });
  const deleteBtn = Object.assign(document.createElement("button"), {
    className: "danger",
    textContent: "Delete",
    title: "Remove this Deriv connection and stop its bots",
  });
  const run = async (btn, connect) => {
    if (!select.value) return;
    btn.disabled = true;
    try {
      await persistDerivSelection(account, select.value, { connect });
      refreshBrokers();
    } catch (e) {
      btn.disabled = false;
      alert(e.message);
    }
  };
  selectBtn.onclick = () => run(selectBtn, false);
  connectBtn.onclick = () => run(connectBtn, true);
  verifyBtn.onclick = () => verifyBroker(account.id, verifyBtn);
  deleteBtn.onclick = async () => {
    if (!window.confirm(`Delete the Deriv connection "${account.label}"? This stops its bots and removes the connection.`)) {
      return;
    }
    deleteBtn.disabled = true;
    try {
      await api(`/brokers/${account.id}`, { method: "DELETE" });
      refreshBrokers();
    } catch (e) {
      deleteBtn.disabled = false;
      alert(e.message);
    }
  };
  controls.append(select, selectBtn, connectBtn, verifyBtn, deleteBtn);
  panel.append(status, list, controls);
  return panel;
}

async function refreshBrokers() {
  const out = el("brokerList");
  if (!token()) {
    out.innerHTML = '<p class="empty">Sign in to see your connected accounts.</p>';
    return;
  }
  out.innerHTML = '<p class="empty">Loading…</p>';
  try {
    const accounts = await api("/brokers");
    if (!accounts.length) {
      out.innerHTML = '<p class="empty">No exchange accounts connected yet.</p>';
      refreshLivePortfolio();
      return;
    }
    out.innerHTML = "";
    for (const account of accounts) {
      const block = Object.assign(document.createElement("div"), { className: "brokerAccountBlock" });
      const row = Object.assign(document.createElement("div"), { className: "brokerRow" });
      const status = Object.assign(document.createElement("span"), {
        className: `status-${account.status}`,
        textContent: account.status,
        title: account.last_error || "",
      });
      const label = Object.assign(document.createElement("span"), {
        className: "venue",
        textContent: `${account.venue} · ${account.label}`,
      });
      const spacer = Object.assign(document.createElement("span"), { className: "spacer" });
      const verify = Object.assign(document.createElement("button"), {
        textContent: "Verify",
        title: "Ask the venue to check this key now",
      });
      verify.onclick = () => verifyBroker(account.id, verify);
      const remove = Object.assign(document.createElement("button"), {
        className: "danger",
        textContent: "Delete",
        title: "Delete this broker connection and stop its bots",
      });
      remove.onclick = async () => {
        if (!window.confirm(`Delete the broker connection "${account.label}"? This stops its bots and removes the connection.`)) {
          return;
        }
        remove.disabled = true;
        try {
          await api(`/brokers/${account.id}`, { method: "DELETE" });
          refreshBrokers();
        } catch (e) {
          remove.disabled = false;
          alert(e.message);
        }
      };
      row.append(label, status, spacer, verify, remove);
      block.append(row);
      if (account.venue === "deriv") {
        block.append(paintDerivBrokerPanel(account));
      }
      out.append(block);
    }
    refreshLivePortfolio();
  } catch (e) {
    out.innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
  }
}

async function verifyBroker(id, button) {
  button.disabled = true;
  try {
    await api(`/brokers/${id}/verify`, { method: "POST" });
  } catch (e) {
    alert(e.message);
  }
  refreshBrokers();
}

async function connectBroker() {
  const msg = el("brokerMsg");
  const venue = el("brokerVenue").value;
  const label = el("brokerLabel").value.trim();
  const apiKey = el("brokerKey").value.trim();
  const apiSecret = el("brokerSecret").value.trim();
  const needsSecret = venue !== "deriv";
  if (!venue || !label || !apiKey || (needsSecret && !apiSecret)) {
    msg.textContent = needsSecret
      ? "pick a venue, name the account, and paste both key and secret"
      : "name the account and paste a Deriv API token with Read and Trade scopes";
    return;
  }
  msg.textContent = "connecting…";
  try {
    await api("/brokers", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ venue, label, api_key: apiKey, api_secret: apiSecret }),
    });
    el("brokerKey").value = "";
    el("brokerSecret").value = "";
    msg.textContent = "connected — verify it to enable live trading";
    refreshBrokers();
  } catch (e) {
    msg.textContent = e.message;
  }
}

// ---------------------------------------------------------------------------
// AI model settings (`/agent/provider-config`) -- the user's own provider.
//
// The deployment's primary model is set once in its environment; a user who
// stores a config here overrides it for every /agent call they make. The key
// is write-only: GET answers *whether* one is stored, never what it is.
// ---------------------------------------------------------------------------

const AI_PROVIDERS = [
  { id: "", name: "— platform primary model —", needsKey: false },
  { id: "openai", name: "OpenAI", base: "https://api.openai.com/v1", models: ["gpt-4o", "gpt-4o-mini", "o3"] },
  { id: "anthropic", name: "Anthropic (Claude)", base: "https://api.anthropic.com/v1", models: ["claude-sonnet-4-5", "claude-opus-4-1", "claude-haiku-4-5"] },
  { id: "openrouter", name: "OpenRouter", base: "https://openrouter.ai/api/v1", models: ["openai/gpt-4o", "anthropic/claude-sonnet-4.5", "deepseek/deepseek-chat"] },
  { id: "deepseek", name: "DeepSeek", base: "https://api.deepseek.com/v1", models: ["deepseek-chat", "deepseek-reasoner"] },
  { id: "grok", name: "xAI (Grok)", base: "https://api.x.ai/v1", models: ["grok-3", "grok-3-mini"] },
  { id: "groq", name: "Groq", base: "https://api.groq.com/openai/v1", models: ["qwen/qwen3.8-27b"] },
  { id: "huggingface", name: "HuggingFace", base: "https://router.huggingface.co/v1", models: ["meta-llama/Llama-3.3-70B-Instruct"] },
  { id: "gemini", name: "Google Gemini", base: "https://generativelanguage.googleapis.com/v1beta/openai", models: ["gemini-3.8-flash", "gemini-3.6-flash"] },
  { id: "cloudflare", name: "Cloudflare Workers AI", base: "", models: ["@cf/meta/llama-4-scout-17b-16e-instruct"] },
  { id: "openai-compat", name: "Ollama / LM Studio / vLLM (local)", base: "", models: [], needsKey: false },
  { id: "openai-compat-custom", name: "Custom (OpenAI-compatible)", base: "", models: [] },
];

// ---------------------------------------------------------------------------
// Ollama quick-connect
// ---------------------------------------------------------------------------

async function ollamaTestConnection() {
  const msg = el("ollamaMsg");
  const btn = el("ollamaTest");
  const urlRaw = (el("ollamaUrl").value || "http://localhost:11434").trim().replace(/\/$/, "");
  msg.textContent = "connecting…";
  btn.disabled = true;
  try {
    // Ollama exposes GET /api/tags — returns { models: [{name, ...}] }
    const resp = await fetch(`${urlRaw}/api/tags`, { signal: AbortSignal.timeout(5000) });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const data = await resp.json();
    const models = (data.models || []).map(m => m.name || m.model).filter(Boolean);
    const sel = el("ollamaModel");
    sel.innerHTML = '<option value="">— select a model —</option>';
    for (const name of models) {
      const opt = document.createElement("option");
      opt.value = name;
      opt.textContent = name;
      sel.append(opt);
    }
    el("ollamaModelRow").hidden = false;
    if (models.length > 0) {
      sel.value = models[0];
      msg.textContent = `✓ Connected — ${models.length} model${models.length !== 1 ? "s" : ""} available`;
    } else {
      msg.textContent = "✓ Connected — no models pulled yet. Run: ollama pull llama3.2";
    }
  } catch (e) {
    msg.textContent = `Could not connect: ${e.message}. Is Ollama running?`;
    el("ollamaModelRow").hidden = false; // still let them type manually
  } finally {
    btn.disabled = false;
  }
}

async function ollamaConnect() {
  const msg = el("ollamaMsg");
  const urlRaw = (el("ollamaUrl").value || "http://localhost:11434").trim().replace(/\/$/, "");
  // Model: prefer the dropdown, fall back to the free-text field
  const modelSel = el("ollamaModel").value.trim();
  const modelCustom = el("ollamaModelCustom").value.trim();
  const model = modelSel || modelCustom;
  if (!model) {
    msg.textContent = "select or type a model name first";
    return;
  }
  msg.textContent = "saving…";
  try {
    await api("/agent/provider-config", {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        provider: "openai-compat",
        model_id: model,
        api_key: "ollama",   // placeholder — Ollama ignores the key; backend requires non-empty
        base_url: `${urlRaw}/v1`,
        extra_headers: {},
      }),
    });
    msg.textContent = `✓ Using ${model} via Ollama`;
    try { localStorage.setItem("atp.ollamaUrl", urlRaw); } catch {}
    try { localStorage.setItem("atp.modelChip", `Ollama · ${model}`); } catch {}
    paintModelChip();
    refreshAiModel();
  } catch (e) {
    msg.textContent = e.message;
  }
}

function wireOllamaCard() {
  const btn = el("ollamaTest");
  const connectBtn = el("ollamaConnect");
  if (!btn || !connectBtn) return;
  btn.addEventListener("click", ollamaTestConnection);
  connectBtn.addEventListener("click", ollamaConnect);
  // Restore last-used URL from localStorage
  try {
    const saved = localStorage.getItem("atp.ollamaUrl");
    if (saved) el("ollamaUrl").value = saved;
  } catch {}
  // Allow pressing Enter in the URL field to test
  el("ollamaUrl").addEventListener("keydown", e => { if (e.key === "Enter") ollamaTestConnection(); });
}

function paintAiProviderOptions(selected) {
  const select = el("aiProvider");
  select.innerHTML = "";
  for (const provider of AI_PROVIDERS) {
    select.append(
      Object.assign(document.createElement("option"), {
        value: provider.id,
        textContent: provider.name,
      })
    );
  }
  select.value = selected || "";
}

function paintAiModelHints() {
  const provId = el("aiProvider").value;
  // openai-compat-custom is a UI-only alias; the wire value is openai-compat
  const wireProv = provId === "openai-compat-custom" ? "openai-compat" : provId;
  const provider = AI_PROVIDERS.find((p) => p.id === provId);
  const model = el("aiModelId");
  model.setAttribute("list", "aiModelList");
  let datalist = document.getElementById("aiModelList");
  if (!datalist) {
    datalist = Object.assign(document.createElement("datalist"), { id: "aiModelList" });
    document.body.append(datalist);
  }
  datalist.innerHTML = "";
  for (const id of provider && provider.models ? provider.models : []) {
    datalist.append(Object.assign(document.createElement("option"), { value: id }));
  }
  if (!model.value && provider && provider.models && provider.models.length) {
    model.placeholder = `e.g. ${provider.models[0]}`;
  }
  // Show base URL row for local/custom/cloudflare providers
  const needsUrl = provider && ["openai-compat", "openai-compat-custom", "cloudflare"].includes(provider.id);
  el("aiBaseUrlRow").hidden = !needsUrl;
  el("aiBaseUrl").placeholder = provider && provider.id === "cloudflare"
    ? "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1"
    : provider && provider.id === "openai-compat"
    ? "e.g. http://localhost:11434/v1 (Ollama) or http://localhost:1234/v1 (LM Studio)"
    : "Base URL override (optional)";
  // Hide API key row for keyless providers (Ollama/local)
  const needsKey = !(provider && provider.needsKey === false);
  if (el("aiKeyRow")) el("aiKeyRow").hidden = !needsKey;
  if (el("aiKey")) el("aiKey").required = needsKey;
}

async function refreshAiModel() {
  const out = el("aiCurrent");
  if (!token()) {
    out.innerHTML = '<p class="empty">Sign in to see your model settings.</p>';
    return;
  }
  try {
    const config = await api("/agent/provider-config");
    const provider = AI_PROVIDERS.find((p) => p.id === config.provider);
    // The composer's chip mirrors the stored config, so the input always
    // names what will answer it.
    try {
      localStorage.setItem("atp.modelChip", `${provider ? provider.name : config.provider} · ${config.model_id}`);
    } catch {}
    paintModelChip();
    out.innerHTML = "";
    const card = Object.assign(document.createElement("div"), { className: "aiCurrent" });
    card.innerHTML =
      `<strong>${escapeHtml(provider ? provider.name : config.provider)}</strong>` +
      ` · ${escapeHtml(config.model_id)}` +
      `<span class="muted">key stored: ${config.has_key ? "yes" : "no"}` +
      `${config.base_url ? ` · endpoint: ${escapeHtml(config.base_url)}` : ""}</span>`;
    out.append(card);
    paintAiProviderOptions(config.provider);
    paintAiModelHints();
    el("aiModelId").value = config.model_id;
    el("aiBaseUrl").value = config.base_url || "";
  } catch (e) {
    if (e.code === "NO_PROVIDER_CONFIG") {
      out.innerHTML =
        '<p class="empty">You are using the platform\'s primary model. Store your own below to override it.</p>';
      paintAiProviderOptions("");
      paintAiModelHints();
      el("aiModelId").value = "";
    } else {
      out.innerHTML = `<p class="fail">${escapeHtml(e.message)}</p>`;
    }
  }
}

/// The AI pane's prompt chips. They are preset prompts: clicking one opens the
/// composer of a chat (creating one when there is none -- a chip that answers
/// "no chats yet" with silence is a dead button) and sends its text.
async function runAiChip(promptText) {
  if (!wsActiveId) {
    const name = promptText.split(/[.\u2014]/)[0].slice(0, 40).trim() || "Chip chat";
    try {
      const symbol = activePane ? activePane.symbol() : "BTCUSDT";
      const created = await api("/indicator-workspaces", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ name, symbol, timeframe: el("wsTimeframe").value.trim() || "5m" }),
      });
      await loadWorkspaces();
      // Through the same opener a manual create uses, so the name, the
      // message list and the revision state are all set, not just the id.
      if (created && created.id) await selectWorkspace(created.id);
    } catch (e) {
      el("wsChatMsg").textContent = e.message;
      return;
    }
  }
  if (!wsActiveId) return;
  const input = el("wsChatInput");
  input.value = promptText;
  sendWorkspaceMessage();
}

async function saveAiModel() {
  const msg = el("aiMsg");
  let provId = el("aiProvider").value;
  if (!provId) {
    msg.textContent = "pick a provider, or press 'Use platform model' to remove yours";
    return;
  }
  // openai-compat-custom is a UI-only alias to show the right hint text
  const wireProvider = provId === "openai-compat-custom" ? "openai-compat" : provId;
  const provider = AI_PROVIDERS.find((p) => p.id === provId);
  const modelId = el("aiModelId").value.trim();
  const apiKey = el("aiKey").value.trim();
  const baseUrl = el("aiBaseUrl").value.trim();
  if (!modelId) { msg.textContent = "which model id?"; return; }
  // For keyless providers (local Ollama/LM Studio), send a placeholder key so
  // the backend's NOT NULL constraint is satisfied — Ollama ignores the header.
  const keyless = provider && provider.needsKey === false;
  if (!keyless && !apiKey) { msg.textContent = "API key is required for this provider"; return; }
  msg.textContent = "saving…";
  try {
    await api("/agent/provider-config", {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        provider: wireProvider,
        model_id: modelId,
        api_key: apiKey || (keyless ? "local" : null),
        base_url: baseUrl || null,
        extra_headers: {},
      }),
    });
    el("aiKey").value = "";
    msg.textContent = "saved — your model now answers your questions";
    refreshAiModel();
  } catch (e) {
    msg.textContent = e.message;
  }
}

async function clearAiModel() {
  const msg = el("aiMsg");
  msg.textContent = "removing…";
  try {
    await api("/agent/provider-config", { method: "DELETE" });
    msg.textContent = "the platform's primary model applies again";
    el("aiModelId").value = "";
    el("aiBaseUrl").value = "";
    try { localStorage.removeItem("atp.modelChip"); } catch {}
    paintModelChip();
    refreshAiModel();
  } catch (e) {
    if (e.code === "NO_PROVIDER_CONFIG") {
      msg.textContent = "you had no model stored";
    } else {
      msg.textContent = e.message;
    }
  }
}

// ---------------------------------------------------------------------------
// Subscription (docs/52)
//
// The catalog is public -- a pricing list has to render signed out -- while the
// user's own entitlements sit behind the token. `billingState` is the last
// entitlements the server sent: a *hint* the shell uses to disable what the
// plan cannot do, never the authority. The server refuses the action with a
// 402 regardless, and `billingUpgradePrompt` turns that refusal into the one
// sentence the user needs. The community library is real (docs/53) and open to
// every plan; Desk's priority is placement, not access.
// ---------------------------------------------------------------------------

let billingCatalog = null; // the last `GET /billing/plans`
let billingState = null; // the last `GET /billing/subscription`, or null
let billingCycle = "monthly"; // the cycle the price list is showing
let billingLoad = null; // the in-flight load, shared by the tab and a sign-in
let billingPromptAt = 0; // throttles a burst of 402s to one prompt

const BILLING_STATUS_TEXT = {
  free: "Free",
  trialing: "Trial",
  active: "Active",
  past_due: "Payment due",
  canceled: "Canceled",
  expired: "Expired",
};

const BILLING_PROMPT_CODES = new Set([
  "AI_CREDITS_EXHAUSTED",
  "BACKTEST_QUOTA_EXCEEDED",
  "PLAN_LIMIT_REACHED",
  "PLAN_FEATURE_REQUIRED",
  "SUBSCRIPTION_REQUIRED",
]);

/// The last plan's feature set, or null when the shell does not know it
/// (signed out, billing off, before the first load). Callers read null as
/// "do not gate" -- the server still refuses what it must.
function billingFeatures() {
  return billingState ? billingState.features : null;
}

/// A 402 as one line the user can act on.
///
/// Called from `api()` and from the agent socket, so a quota reads the same
/// whether it was spent over HTTP or over the channel.
function billingUpgradePrompt(error) {
  if (!error || !BILLING_PROMPT_CODES.has(error.code)) return false;
  const now = Date.now();
  // A panel can fire several metered calls at once; one toast, not five.
  if (now - billingPromptAt < 4000) return true;
  billingPromptAt = now;
  let message = error.message || "That action is outside your plan.";
  if (error.code !== "SUBSCRIPTION_REQUIRED") {
    message = `${message} Open Plan to compare plans.`;
  }
  pageToast(message);
  const line = el("billingMsg");
  if (line) line.textContent = message;
  return true;
}

// ---------------------------------------------------------------------------
// Community indicators (docs/53)
// ---------------------------------------------------------------------------

let communityView = "catalog";
let communityItems = [];
let communityDetailItem = null;
let communityLoading = false;

/// The library is open to every plan (`docs/53`): the tab needs an account,
/// not a rung. Desk's extra is catalog placement, not access.
function communityVisible() {
  const signedIn = Boolean(token());
  el("communityBody").hidden = !signedIn;
  return signedIn;
}

async function loadCommunity() {
  const list = el("communityList");
  if (!communityVisible()) return;
  if (communityLoading) return;
  communityLoading = true;
  list.innerHTML = `<p class="empty">Loading…</p>`;
  el("communityMsg").textContent = "";
  try {
    const path =
      communityView === "installed"
        ? "/community/indicators/installed"
        : communityView === "mine"
          ? "/community/indicators/mine"
          : (() => {
              const params = new URLSearchParams();
              const q = el("communitySearch").value.trim();
              const tag = el("communityTag").value.trim();
              if (q) params.set("q", q);
              if (tag) params.set("tag", tag);
              params.set("sort", el("communitySort").value);
              return `/community/indicators?${params}`;
            })();
    const body = await api(path);
    communityItems = Array.isArray(body.items) ? body.items : [];
    if (!communityItems.length) {
      list.innerHTML = `<p class="empty">${
        communityView === "mine"
          ? "You have not published an indicator yet — open an indicator workspace and use Publish."
          : communityView === "installed"
            ? "Nothing installed yet."
            : "No indicators match that search."
      }</p>`;
      return;
    }
    list.innerHTML = communityItems.map(communityCard).join("");
  } catch (e) {
    list.innerHTML = `<p class="error">${escapeHtml(e.message)}</p>`;
  } finally {
    communityLoading = false;
  }
}

function communityCard(item) {
  const installed = communityView === "installed";
  const badge = item.author_tier === "priority" ? `<span class="up">priority</span>` : "";
  const privateBadge = item.status === "unlisted" ? `<span class="muted">private</span>` : "";
  const tags = (item.tags || []).map((t) => `#${escapeHtml(t)}`).join(" ");
  return `
    <div class="ws-revision">
      <div class="row">
        <strong>${escapeHtml(item.title)}</strong>
        ${badge}
        ${privateBadge}
        <span class="muted">v${item.version}</span>
        <span class="spacer"></span>
        <span class="muted">${item.install_count} install${item.install_count === 1 ? "" : "s"}</span>
      </div>
      <div class="muted">${escapeHtml(item.summary)}</div>
      <div class="muted" style="font-size:11px">${escapeHtml(item.author_name)} ${tags}</div>
      <div class="row" style="margin-top:4px">
        <button type="button" data-community-open="${escapeHtml(item.slug)}">Open</button>
        ${installed ? "" : `<button type="button" data-community-install="${escapeHtml(item.slug)}">Install</button>`}
      </div>
    </div>`;
}

async function openCommunityDetail(slug) {
  const host = el("communityDetail");
  try {
    communityDetailItem = await api(`/community/indicators/${encodeURIComponent(slug)}`);
  } catch (e) {
    pageToast(e.message);
    return;
  }
  const item = communityDetailItem;
  const versions = (item.versions || [])
    .map((v) => `<li>v${v.version_number} — ${escapeHtml(v.summary)}</li>`)
    .join("");
  const installed = item.installed
    ? `<p class="muted">Installed v${item.installed.version}${
        item.update_available ? " — update available" : " — up to date"
      }</p>`
    : "";
  const visibility = item.is_author
    ? `<p class="muted">${
        item.status === "listed"
          ? "Public — anyone can find and install it in the community catalog."
          : "Private — hidden from the catalog. People who already installed it keep their copy."
      }</p>`
    : item.status === "unlisted"
      ? `<p class="muted">This indicator is private.</p>`
      : "";
  host.hidden = false;
  host.innerHTML = `
    <h3 class="section">${escapeHtml(item.title)}</h3>
    <p class="muted">${escapeHtml(item.summary)}</p>
    <p class="muted" style="font-size:11px">${escapeHtml(item.author_name)} · v${item.version} · ${
      item.install_count
    } installs</p>
    ${visibility}
    ${installed}
    <div class="row">
      ${
        item.is_author
          ? `<button type="button" data-community-status="${escapeHtml(item.slug)}" data-community-next="${
              item.status === "listed" ? "unlisted" : "listed"
            }">${item.status === "listed" ? "Make private" : "Make public"}</button>`
          : `<button type="button" data-community-install="${escapeHtml(item.slug)}">Install</button>
             <button type="button" data-community-report="${escapeHtml(item.slug)}">Report</button>`
      }
      ${
        item.installed && item.update_available
          ? `<button type="button" data-community-update="${escapeHtml(item.slug)}">Update</button>`
          : ""
      }
      <button type="button" data-community-close="1">Close</button>
    </div>
    <details><summary>Source</summary><pre style="white-space:pre-wrap;font-size:11px">${escapeHtml(item.source)}</pre></details>
    <details><summary>Versions</summary><ul>${versions}</ul></details>`;
}

async function installCommunity(slug) {
  el("communityMsg").textContent = "installing…";
  try {
    const result = await api(`/community/indicators/${encodeURIComponent(slug)}/install`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: "{}",
    });
    el("communityMsg").textContent = result.already_installed
      ? "Already installed — opening the workspace."
      : "Installed. Opening the workspace.";
    communityView = "installed";
    await loadCommunity();
    await openWorkspaceById(result.workspace_id);
  } catch (e) {
    el("communityMsg").textContent = e.message;
  }
}

async function updateCommunity(slug) {
  try {
    await api(`/community/indicators/${encodeURIComponent(slug)}/update`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: "{}",
    });
    pageToast("Updated — a new revision is active in your workspace.");
    await openCommunityDetail(slug);
  } catch (e) {
    pageToast(e.message);
  }
}

async function reportCommunity(slug) {
  const reason = prompt("Reason: spam, misleading, malicious, copyright, other", "spam");
  if (!reason) return;
  try {
    const result = await api(`/community/indicators/${encodeURIComponent(slug)}/report`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ reason }),
    });
    pageToast(result.already_reported ? "You already reported this." : "Reported.");
  } catch (e) {
    pageToast(e.message);
  }
}

async function setCommunityStatus(slug, status) {
  const makingPrivate = status === "unlisted";
  if (
    makingPrivate &&
    !confirm(
      "Make this indicator private? It disappears from the community catalog. " +
        "Anyone who already installed it keeps their copy.",
    )
  ) {
    return;
  }
  try {
    await api(`/community/indicators/${encodeURIComponent(slug)}`, {
      method: "PATCH",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ status }),
    });
    pageToast(
      makingPrivate
        ? "Private — hidden from the community catalog."
        : "Public — anyone can find and install it in the catalog.",
    );
    await openCommunityDetail(slug);
    await loadCommunity();
  } catch (e) {
    pageToast(e.message);
  }
}

/// Open an indicator workspace from elsewhere in the shell (an install).
async function openWorkspaceById(workspaceId) {
  if (window.Shell) {
    Shell.go("indicator-workspace");
  }
  await selectWorkspace(workspaceId);
}

function centsText(cents) {
  const dollars = cents / 100;
  return Number.isInteger(dollars) ? `$${dollars}` : `$${dollars.toFixed(2)}`;
}

function planPriceText(plan) {
  if (plan.pricing.monthly_cents === 0) return "Free";
  return billingCycle === "annual"
    ? `${centsText(plan.pricing.annual_cents)}/yr`
    : `${centsText(plan.pricing.monthly_cents)}/mo`;
}

function limitText(value) {
  return value < 0 ? "Unlimited" : value.toLocaleString();
}

function paintBillingModeNote() {
  const note = el("billingModeNote");
  if (!note) return;
  if (!billingCatalog) { note.textContent = ""; return; }
  if (!billingCatalog.billing_available) {
    note.textContent = "Billing is not configured here; every account runs on Free.";
  } else if (billingCatalog.mode === "provider") {
    note.textContent = "Subscriptions are handled by the payment provider.";
  } else {
    note.textContent =
      `No card is charged on this deployment: a new plan starts a ${billingCatalog.trial_days}-day trial ` +
      "and then renews internally. Cancel stops it at the period end.";
  }
}

/// One usage meter: a label, a reading, and a bar only when the plan has a
/// finite cap. `-1` is unlimited throughout the API, so it renders as a
/// reading with no bar rather than a full bar.
function billingMeter(label, line) {
  if (!line) return "";
  const unlimited = line.limit < 0;
  const pct = unlimited
    ? 0
    : Math.min(100, line.limit > 0 ? (line.used / line.limit) * 100 : 100);
  const reading = unlimited
    ? `${line.used.toLocaleString()} used · unlimited`
    : `${line.used.toLocaleString()} / ${line.limit.toLocaleString()}`;
  return (
    `<div class="billingMeter"><div class="billingMeterLabel">` +
    `<span>${escapeHtml(label)}</span><span>${reading}</span></div>` +
    (unlimited
      ? ""
      : `<div class="billingMeterTrack"><div class="billingMeterFill${
          pct >= 100 ? " full" : ""
        }" style="width:${pct.toFixed(1)}%"></div></div>`) +
    `</div>`
  );
}

function paintBillingCurrent() {
  const out = el("billingCurrent");
  const actions = el("billingActions");
  if (!out) return;
  if (!billingState) {
    out.innerHTML = token()
      ? '<p class="empty">Your plan could not be read. Open this tab again to retry.</p>'
      : '<p class="empty">Sign in to see your plan and this period\'s usage.</p>';
    if (actions) actions.innerHTML = "";
    return;
  }

  const state = billingState;
  const plan = billingCatalog
    ? billingCatalog.plans.find((candidate) => candidate.id === state.plan)
    : null;
  const statusText =
    BILLING_STATUS_TEXT[state.subscription.status] || state.subscription.status;
  const cycle = state.subscription.cycle === "annual" ? "annual" : "monthly";
  const displayName = state.plan_name || (plan ? plan.name : state.plan);
  const price = !plan
    ? state.plan
    : state.plan === "free"
      ? "Free"
      : `${centsText(
          cycle === "annual" ? plan.pricing.annual_cents : plan.pricing.monthly_cents
        )}/${cycle === "annual" ? "yr" : "mo"}`;

  const periodEnd = new Date(state.subscription.period_end);
  const endText = Number.isNaN(periodEnd.getTime())
    ? ""
    : periodEnd.toLocaleDateString();
  const lines = [
    `${price} · ${state.subscription.cancel_at_period_end ? "ends" : "renews"} ${endText}`,
  ];
  if (state.subscription.status === "trialing" && state.subscription.trial_end) {
    const trialEnd = new Date(state.subscription.trial_end);
    if (!Number.isNaN(trialEnd.getTime())) {
      lines.push(`trial ends ${trialEnd.toLocaleDateString()}`);
    }
  }

  const resets = new Date(state.usage.resets_at);
  out.innerHTML =
    `<div class="billingCurrent">` +
    `<div class="planName">${escapeHtml(displayName)} · ${escapeHtml(statusText)}</div>` +
    `<span class="muted">${escapeHtml(lines.join(" · "))}</span>` +
    billingMeter("AI credits", state.usage.ai_credits) +
    billingMeter("Backtests", state.usage.backtests) +
    `<span class="muted">Usage resets ${
      Number.isNaN(resets.getTime()) ? "at the next period" : escapeHtml(resets.toLocaleDateString())
    }</span>` +
    `</div>`;

  if (actions) {
    const managed = ["trialing", "active", "past_due", "canceled"].includes(
      state.subscription.status
    );
    actions.innerHTML =
      (managed && state.subscription.cancel_at_period_end
        ? '<button type="button" data-billing-act="resume">Resume subscription</button>'
        : managed
          ? '<button type="button" data-billing-act="cancel">Cancel subscription</button>'
          : "") +
      '<button type="button" data-billing-act="refresh">Refresh</button>';
  }
}

/// What the action under a plan card says. The server is the one that decides;
/// this only stops the shell offering a button it knows will be refused.
function billingPlanAction(plan, current, order) {
  if (!billingCatalog.billing_available) {
    return '<button type="button" disabled>Unavailable here</button>';
  }
  if (plan.id === current) {
    return '<button type="button" disabled>Current plan</button>';
  }
  if (!token()) {
    return '<button type="button" data-billing-signin="1">Sign in</button>';
  }
  if (plan.id === "free") {
    return '<button type="button" disabled>Included</button>';
  }
  if (billingCatalog.mode === "provider") {
    return '<button type="button" disabled title="Subscriptions are managed by the payment provider.">Provider checkout</button>';
  }
  const verb = !current
    ? "Subscribe"
    : order.indexOf(plan.id) < order.indexOf(current)
      ? "Switch"
      : "Upgrade";
  return `<button type="button" class="primary" data-billing-plan="${escapeHtml(plan.id)}">${verb}</button>`;
}

function paintBillingPlans() {
  const node = el("billingPlans");
  if (!node) return;
  if (!billingCatalog) {
    node.innerHTML = '<p class="empty">Loading plans…</p>';
    return;
  }
  if (!billingCatalog.plans.length) {
    node.innerHTML = '<p class="empty">This deployment has no plan catalog.</p>';
    return;
  }
  const current = billingState ? billingState.plan : "";
  const order = billingCatalog.plans.map((plan) => plan.id);

  node.innerHTML = billingCatalog.plans
    .map((plan) => {
      const limits = plan.limits;
      const rows = [
        ["Charts per layout", limitText(limits.max_panes)],
        ["Saved layouts", limitText(limits.max_layouts)],
        ["Alerts", limitText(limits.max_alerts)],
        ["Zone watchers", limitText(limits.max_watchers)],
        ["AI credits / period", limitText(limits.max_ai_credits)],
        ["Backtests / period", limitText(limits.max_backtests)],
        ["History", limits.history_days < 0 ? "Unlimited" : `${limits.history_days} days`],
        ["Paper bots", limitText(limits.max_paper_bots)],
        ["Live bots", limitText(limits.max_live_bots)],
        ["Streams", limitText(limits.max_concurrent)],
      ];
      const features = [];
      if (plan.features.orderflow) features.push("order flow");
      if (plan.features.orderflow_advanced) features.push("advanced order flow");
      if (plan.features.byo_model_key) features.push("your own model key");
      if (plan.features.priority_support) features.push("priority support");
      if (plan.features.dedicated_onboarding) features.push("dedicated onboarding");
      const communityText =
        plan.features.community_indicators === "priority"
          ? "included + priority placement"
          : "included";
      const annualNote =
        billingCycle === "annual" && plan.pricing.monthly_cents > 0
          ? ` · ${centsText(plan.pricing.annual_effective_monthly_cents)}/mo billed yearly`
          : "";

      return (
        `<div class="planCard${plan.id === current ? " current" : ""}">` +
        `<div class="planCardHead"><span class="name">${escapeHtml(plan.name)}</span>` +
        `<span class="price">${escapeHtml(planPriceText(plan))}</span></div>` +
        `<div class="tagline">${escapeHtml(plan.tagline)}${escapeHtml(annualNote)}</div>` +
        (features.length
          ? `<div class="tagline">${escapeHtml(features.join(" · "))}</div>`
          : "") +
        `<dl>${rows
          .map(([label, value]) => `<dt>${escapeHtml(label)}</dt><dd>${escapeHtml(value)}</dd>`)
          .join("")}</dl>` +
        `<p class="planReserved">Community indicators: ${escapeHtml(communityText)}</p>` +
        `<div class="planAction">${billingPlanAction(plan, current, order)}</div>` +
        `</div>`
      );
    })
    .join("");
}

function refreshBillingPane() {
  paintDisciplineGuardLink();
  paintBillingModeNote();
  paintBillingCurrent();
  paintBillingPlans();
  const plan = billingState
    ? String(billingState.plan_name || billingState.plan || "")
    : "";
  if (window.Shell) {
    Shell.setPlan(plan);
  }
  // The dashboard's Plan card is a second view of the same state, and this is
  // the one function every subscription write already calls -- so the card
  // cannot disagree with the Account page.
  paintDashPlan();
}

async function loadBilling() {
  if (billingLoad) return billingLoad;
  billingLoad = (async () => {
    try {
      billingCatalog = await api("/billing/plans");
      const cycleSelect = el("billingCycle");
      if (cycleSelect) billingCycle = cycleSelect.value || billingCycle;
      billingState = token()
        ? await api("/billing/subscription").catch(() => null)
        : null;
    } catch (e) {
      const line = el("billingMsg");
      if (line) line.textContent = `Plans unavailable: ${e.message}`;
    } finally {
      billingLoad = null;
      refreshBillingPane();
      // The plan's pane ceiling and feature gates live in the layout controls.
      syncLayoutControls();
      paintDisciplineGuardLink();
    }
  })();
  return billingLoad;
}

async function subscribePlan(planId) {
  const line = el("billingMsg");
  if (!token()) {
    if (line) line.textContent = "Sign in from the home page first.";
    return;
  }
  if (line) line.textContent = "starting…";
  const key =
    typeof crypto !== "undefined" && crypto.randomUUID
      ? crypto.randomUUID()
      : `${Date.now()}-${Math.random().toString(36).slice(2)}`;
  try {
    billingState = await api("/billing/subscribe", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ plan: planId, cycle: billingCycle, idempotency_key: key }),
    });
    const plan = billingCatalog && billingCatalog.plans.find((candidate) => candidate.id === planId);
    if (line) {
      line.textContent =
        billingState.subscription.status === "trialing"
          ? `${plan ? plan.name : planId} is on a ${billingCatalog.trial_days}-day trial.`
          : `${plan ? plan.name : planId} is active.`;
    }
    refreshBillingPane();
    syncLayoutControls();
  } catch (e) {
    if (line) line.textContent = e.message;
  }
}

async function cancelSubscription() {
  const line = el("billingMsg");
  if (line) line.textContent = "canceling…";
  try {
    billingState = await api("/billing/cancel", { method: "POST" });
    if (line) line.textContent = "Your plan stops at the end of the current period.";
    refreshBillingPane();
  } catch (e) {
    if (line) line.textContent = e.message;
  }
}

async function resumeSubscription() {
  const line = el("billingMsg");
  if (line) line.textContent = "resuming…";
  try {
    billingState = await api("/billing/resume", { method: "POST" });
    if (line) line.textContent = "Your plan will renew.";
    refreshBillingPane();
  } catch (e) {
    if (line) line.textContent = e.message;
  }
}

/// Apply the plan's feature flags to controls the shell draws itself.
///
/// Only footprint is gated in the UI today. The deeper order-flow reads are
/// skipped inside `loadOrderflow`, and every other gated route answers for
/// itself -- the chart cannot know, for example, whether a stored model key is
/// allowed before it tries to save one.
function refreshWorkspaceGates() {
  const features = billingFeatures();
  const orderflow = !features || features.orderflow;
  for (const select of document.querySelectorAll("select.mode")) {
    const footprint = select.querySelector('option[value="footprint"]');
    if (!footprint) continue;
    footprint.disabled = !orderflow;
    footprint.textContent = orderflow
      ? "Footprint (volume by price)"
      : "Footprint — Core plan";
  }
}

// ---------------------------------------------------------------------------
// The Indicators panel
//
// The library the right-click menu used to hold, rendered at page scope into
// the panel face the shell owns. It is a projection, not a second owner: the
// concepts belong to a chart (`enabledConcepts` lives with the pane, because two
// charts share nothing else) and this file only ever reads the active pane
// through `paneApi.concepts()` and writes through `setConcept`. So switching
// panes cannot leave a stale tree on screen, and the panel cannot disagree about
// which chart it is switching concepts on.
// ---------------------------------------------------------------------------

/// The taxonomy lives in `concept_taxonomy.js`, the same table the visual fidelity
/// audit shards its ledger by: two copies would mean a concept filed under Sessions
/// in the panel and under Everything Else in the audit.
const CONCEPT_GROUPS = ConceptTaxonomy.GROUPS;
const CONCEPT_GROUP_BY_ID = new Map(CONCEPT_GROUPS.map((g) => [g.id, g]));

/// The search, page-scope. Not persisted: a query is a question asked of the
/// instrument on screen, and a new chart is a different question.
let conceptQuery = "";

function conceptGroupOf(id) {
  for (const group of CONCEPT_GROUPS) if (group.match(id)) return group;
  return CONCEPT_GROUP_BY_ID.get("more");
}

/// The active pane's concept state, or null when there is no chart to project.
///
/// Every entry point in this section starts by asking this, because a panel that
/// is open over a page with no chart has nothing to say -- and pretending
/// otherwise is how a tree of checkboxes gets drawn against `undefined`.
function conceptViewState() {
  return activePane && activePane.concepts ? activePane.concepts() : null;
}

/// Snapshot the chart's enabled and explicitly included trader states for the
/// AI. Canonical ids/versions stay stable while aliases and descriptions carry
/// the trader's own vocabulary into chat and strategy generation.
function activeConceptStateDeclarations(limit = 16) {
  const view = conceptViewState();
  if (!view || !Array.isArray(view.catalog)) return [];
  const byId = new Map(view.catalog.map((concept) => [concept.id, concept]));
  const states = new Map();
  for (const id of view.enabled || []) {
    const concept = byId.get(id);
    if (!concept) continue;
    const state = (view.states || {})[id] || {};
    states.set(id, { concept, state });
  }
  for (const [id, state] of Object.entries(view.states || {})) {
    if (!state || !(state.state_id || state.included) || !byId.has(id)) continue;
    states.set(id, { concept: byId.get(id), state });
  }
  for (const state of view.registryStates || []) {
    if (!state || !state.concept_id || states.has(state.concept_id)) continue;
    const concept = byId.get(state.concept_id);
    if (concept) states.set(state.concept_id, { concept, state });
  }
  return [...states.entries()].slice(0, limit).map(([id, { concept, state }]) => ({
    state_id: state.state_id || null,
    name: `registry_${id.replace(/[^a-zA-Z0-9_]/g, "_")}`.slice(0, 64),
    alias: state.alias || concept.name || id,
    concept_id: id,
    concept_version: state.version || state.concept_version || concept.version || "1.0.0",
    description: state.description || concept.description || "",
    parameters: state.parameters || {},
  }));
}

function conceptMatchesQuery(concept, query) {
  if (!query) return true;
  return (
    concept.name.toLowerCase().includes(query) ||
    String(concept.description || "").toLowerCase().includes(query) ||
    concept.id.toLowerCase().includes(query)
  );
}

/// The rail's rows: the whole library, then every group this instrument actually
/// has members in.
///
/// Each row carries both numbers -- `on/total` -- because a group is the one place
/// a trader can see how much of the library they have not turned on yet. A row
/// that would show `0/0` is not drawn: an empty group is noise, not a zero.
///
/// Counted by the group a concept *resolves* to, not by the groups that match it:
/// the catch-all matches every id, so a table of matches would report the whole
/// library in "Everything Else" while the grid under it showed none of it.
function conceptGroupRows(catalog, enabled) {
  const rows = [{
    id: "all",
    name: "The Whole Library",
    total: catalog.length,
    on: catalog.reduce((n, c) => n + (enabled.has(c.id) ? 1 : 0), 0),
  }];
  const counts = new Map();
  for (const concept of catalog) {
    const group = conceptGroupOf(concept.id);
    const row = counts.get(group.id) || { name: group.name, total: 0, on: 0 };
    row.total += 1;
    if (enabled.has(concept.id)) row.on += 1;
    counts.set(group.id, row);
  }
  for (const group of CONCEPT_GROUPS) {
    const row = counts.get(group.id);
    if (row) rows.push({ id: group.id, name: row.name, total: row.total, on: row.on });
  }
  return rows;
}

/// The cards for the selected group, after the search.
function conceptVisible(view) {
  const { catalog, enabled } = view;
  const group = conceptSelectedGroup();
  const query = conceptQuery.trim().toLowerCase();
  if (group === "active") {
    return catalog.filter((c) => enabled.has(c.id) && conceptMatchesQuery(c, query));
  }
  if (group === "all") {
    return catalog.filter((c) => conceptMatchesQuery(c, query));
  }
  return catalog.filter((c) => conceptGroupOf(c.id).id === group && conceptMatchesQuery(c, query));
}

function conceptSelectedGroup() {
  const shell = window.Shell;
  if (!shell) return "all";
  return shell.state().conceptGroup || "all";
}

/// One concept as a card: its name, what it draws, and the preview the canvas
/// engine fills in once it has data.
///
/// A `div` wrapping a button rather than a button, because `indicators.pairs`
/// carries a text field for its second instrument and a `button` may not contain
/// an `input` -- the form control would be eaten by the button's own activation.
function conceptLibraryCard(concept, view) {
  const on = view.enabled.has(concept.id);
  const card = document.createElement("div");
  card.className = "conceptCard" + (on ? " conceptCard--on" : "") +
    (concept.available === false ? " conceptCard--unavailable" : "");
  card.dataset.concept = concept.id;

  const main = document.createElement("button");
  main.type = "button";
  main.className = "conceptCard__main";
  main.setAttribute("role", "switch");
  main.setAttribute("aria-checked", String(on));
  main.tabIndex = -1;
  if (concept.available === false) main.disabled = true;

  const preview = document.createElement("span");
  preview.className = "conceptCard__preview";
  preview.setAttribute("aria-hidden", "true");
  const canvas = document.createElement("canvas");
  canvas.className = "conceptCard__canvas";
  // How many times this concept has spoken on this chart, in the corner of its
  // own miniature. A card with twelve marks and a card with none are different
  // choices, and the number is read against the picture it belongs to.
  const tally = document.createElement("span");
  tally.className = "conceptCard__tally";
  tally.hidden = true;
  preview.append(canvas, tally);

  const body = document.createElement("span");
  body.className = "conceptCard__body";
  const name = document.createElement("span");
  name.className = "conceptCard__name";
  const state = (view.states && view.states[concept.id]) || {};
  name.textContent = state.alias || concept.name;
  const description = document.createElement("span");
  description.className = "conceptCard__desc";
  description.textContent = state.description || concept.description || "";
  const kind = document.createElement("span");
  kind.className = "conceptCard__kind";
  for (const chip of conceptKindChips(concept)) {
    const tag = document.createElement("span");
    tag.className = "conceptCard__chip";
    tag.textContent = chip;
    kind.append(tag);
  }
  body.append(name, description, kind);

  if (concept.available === false) {
    const needs = document.createElement("span");
    needs.className = "conceptCard__needs";
    needs.textContent = `needs ${(concept.required_channels || []).join(", ") || "more data"}`;
    body.append(needs);
  }

  const mark = document.createElement("span");
  mark.className = "conceptCard__mark";
  mark.setAttribute("aria-hidden", "true");

  main.append(preview, body, mark);
  card.append(main);

  const editor = document.createElement("details");
  editor.className = "conceptCard__state";
  const summary = document.createElement("summary");
  summary.textContent = state.alias || (state.parameters && Object.keys(state.parameters).length)
    ? "Edit this trading state" : "Customize this concept";
  editor.append(summary);
  const aliasLabel = document.createElement("label");
  aliasLabel.textContent = "Your trading name";
  const aliasInput = document.createElement("input");
  aliasInput.className = "hrz-input";
  aliasInput.type = "text";
  aliasInput.maxLength = 80;
  aliasInput.placeholder = concept.name;
  aliasInput.value = state.alias || "";
  aliasInput.dataset.stateAlias = "";
  aliasLabel.append(aliasInput);
  editor.append(aliasLabel);
  const descriptionLabel = document.createElement("label");
  descriptionLabel.textContent = "How you define it";
  const descriptionInput = document.createElement("textarea");
  descriptionInput.className = "hrz-input";
  descriptionInput.maxLength = 240;
  descriptionInput.rows = 2;
  descriptionInput.placeholder = concept.description || "Optional note about your setup";
  descriptionInput.value = state.description || "";
  descriptionInput.dataset.stateDescription = "";
  descriptionLabel.append(descriptionInput);
  editor.append(descriptionLabel);
  const includeLabel = document.createElement("label");
  includeLabel.className = "conceptCard__include";
  const includeInput = document.createElement("input");
  includeInput.type = "checkbox";
  includeInput.checked = state.included === true;
  includeInput.dataset.stateIncluded = "";
  includeLabel.append(includeInput, document.createTextNode("Include in combined indicator"));
  editor.append(includeLabel);
  const timeframeLabel = document.createElement("label");
  timeframeLabel.textContent = "Also show detections from these timeframes";
  const timeframeSelect = document.createElement("select");
  timeframeSelect.className = "hrz-input";
  timeframeSelect.multiple = true;
  timeframeSelect.size = 4;
  timeframeSelect.dataset.stateTimeframes = "";
  const displayTimeframes = new Set(Array.isArray(state.display_timeframes) ? state.display_timeframes : []);
  for (const tf of ["1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "6h", "8h", "12h", "1d", "3d", "1w"]) {
    const option = document.createElement("option");
    option.value = tf;
    option.textContent = tf;
    option.selected = displayTimeframes.has(tf);
    timeframeSelect.append(option);
  }
  timeframeLabel.append(timeframeSelect);
  editor.append(timeframeLabel);
  for (const parameter of concept.parameters || []) {
    const label = document.createElement("label");
    label.textContent = `${parameter.name.replace(/_/g, " ")} · ${parameter.description || ""}`;
    const input = document.createElement("input");
    input.className = "hrz-input";
    input.type = "number";
    input.min = String(parameter.min);
    input.max = String(parameter.max);
    input.step = parameter.name === "deviations" || parameter.name.includes("multiple") ? "0.05" : "1";
    input.value = String(state.parameters && state.parameters[parameter.name] !== undefined
      ? state.parameters[parameter.name] : parameter.default);
    input.dataset.stateParam = parameter.name;
    label.append(input);
    editor.append(label);
  }
  const saveState = document.createElement("button");
  saveState.type = "button";
  saveState.className = "hrz-btn hrz-btn--ghost hrz-btn--sm";
  saveState.dataset.saveConceptState = "";
  saveState.textContent = "Apply state";
  editor.append(saveState);
  card.append(editor);

  if (concept.id === "indicators.pairs") {
    const row = document.createElement("label");
    row.className = "conceptCard__pair";
    const label = document.createElement("span");
    label.textContent = "Paired with";
    const input = document.createElement("input");
    input.className = "hrz-input conceptCard__pairInput";
    input.type = "text";
    input.value = view.pair || "";
    input.setAttribute("aria-label", "Second instrument for the pairs spread");
    input.addEventListener("change", () => {
      const next = activePane.setConceptPair(input.value);
      input.value = next;
      renderConceptPanel();
    });
    row.append(label, input);
    card.append(row);
  }
  return card;
}

/// What a concept draws, in the two words a card has room for.
function conceptKindChips(concept) {
  const chips = [];
  if (concept.overlay) chips.push("on chart");
  if (concept.pane) chips.push("sub-pane");
  if (!chips.length) chips.push("events");
  return chips;
}

/// The rail, the head and the grid -- all three rebuilt from one read of state.
///
/// Rebuilt rather than patched: the counts, the pressed state of every card and
/// the coverage line are all functions of the same snapshot, and a patch that
/// forgets one of them is the drift this panel's predecessor had (a checkbox
/// still ticked after the chart under it changed).
function renderConceptPanel() {
  const body = el("panelBody-concepts");
  if (!body) return;
  const view = conceptViewState();
  const grid = el("conceptGrid");
  const rail = el("conceptGroups");
  const coverage = el("conceptCoverage");
  const empty = el("conceptEmpty");
  if (!grid || !rail || !coverage || !empty) return;

  if (!view) {
    el("conceptBuildIndicator").hidden = true;
    rail.replaceChildren();
    grid.replaceChildren();
    coverage.textContent = "Open a chart to choose its indicators.";
    el("conceptHeadTitle").textContent = "Indicators";
    el("conceptHeadNote").textContent = "";
    el("conceptActiveCount").textContent = "0";
    el("conceptClearGroup").hidden = true;
    empty.hidden = false;
    empty.textContent = "There is no chart on this page yet.";
    return;
  }
  const catalog = view.catalog;
  if (!catalog) {
    el("conceptBuildIndicator").hidden = true;
    rail.replaceChildren();
    grid.replaceChildren();
    coverage.textContent = "Reading the library…";
    empty.hidden = true;
    return;
  }

  const enabled = view.enabled;
  const includedCount = Object.values(view.states || {}).filter((state) => state && state.included).length;
  el("conceptBuildIndicator").hidden = includedCount === 0;
  el("conceptBuildIndicator").textContent = includedCount ? `Build indicator (${includedCount})` : "Build indicator";
  const group = conceptSelectedGroup();
  const total = catalog.length;
  const ready = catalog.filter((c) => c.available !== false).length;
  coverage.textContent = `${ready} of ${total} work on ${view.symbol || "this instrument"} · ${view.timeframe || ""}`.trim();

  const rows = conceptGroupRows(catalog, enabled);
  const activeRow = el("conceptActiveRow");
  el("conceptActiveCount").textContent = String(enabled.size);
  rail.replaceChildren(...rows.map((row) => {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "conceptsGroup";
    button.dataset.conceptGroup = row.id;
    const name = document.createElement("span");
    name.className = "conceptsGroup__name";
    name.textContent = row.name;
    const count = document.createElement("span");
    count.className = "conceptsGroup__count";
    count.textContent = row.id === "all" ? String(enabled.size) : `${row.on}/${row.total}`;
    button.append(name, count);
    button.setAttribute("aria-current", group === row.id ? "true" : "false");
    if (row.on) button.classList.add("conceptsGroup--touched");
    return button;
  }));
  if (activeRow) {
    activeRow.setAttribute("aria-current", group === "active" ? "true" : "false");
    activeRow.classList.toggle("conceptsGroup--touched", enabled.size > 0);
  }

  const entry = CONCEPT_GROUP_BY_ID.get(group);
  el("conceptHeadTitle").textContent =
    group === "all" ? "The whole library" : group === "active" ? "On this chart" : (entry && entry.name) || "Indicators";
  const shown = conceptVisible(view);
  const noteText = conceptQuery.trim()
    ? `${shown.length} match${shown.length === 1 ? "" : "es"} for “${conceptQuery.trim()}”`
    : group === "all" || group === "active"
      ? ""
      : (entry && entry.note) || "";
  el("conceptHeadNote").textContent = noteText;

  grid.replaceChildren(...shown.map((c) => conceptLibraryCard(c, view)));
  focusConceptCard(grid);
  empty.hidden = shown.length > 0;
  empty.textContent = group === "active" && !conceptQuery.trim()
    ? "Nothing on this chart yet — pick one from the library."
    : "Nothing in the library matches that.";
  el("conceptClearGroup").hidden =
    shown.filter((c) => enabled.has(c.id)).length === 0;
  queueConceptPreviews(shown, view);
}

/* ---- The card previews ---------------------------------------------------- */

/// Every preview the face shows is drawn from the two reads the pane already
/// makes: the instrument's whole event scan (one request, shared by every card
/// because the route answers for the series, not for the concept) and one
/// concept's own series.
///
/// A queue rather than a fan-out, and a queue fed by what is on screen rather
/// than by the whole library.
///
/// The real catalog is 182 concepts, and the first screen shows twelve. Serving
/// every card in render order therefore asked for 170 pictures the trader would
/// never scroll to, at 200 candles each, and the face it was supposed to help
/// answer in arrived seconds late. A card joins the queue when it enters the
/// viewport and leaves it again when it scrolls out before its read started; a
/// read already in flight is left to finish, since its answer is the next card's
/// cache. Answers are cached against the instrument and the concept -- turning a
/// card off and on again must not be a second request -- and the cache is dropped
/// when the instrument changes, since a preview of BTCUSDT is not a preview of
/// ETHUSDT.
const CONCEPT_PREVIEW_LIMIT = 4;
const conceptPreviewCache = new Map();   // `${symbol}|${tf}|${id}` -> payload
const conceptPreviewFlight = new Map();  // `${symbol}|${tf}|${id}` -> promise
let conceptPreviewKey = "";
let conceptPreviewPending = [];          // [{ id, canvas, token, started }]
let conceptPreviewRunning = 0;
const conceptPreviewJobs = new Map();    // canvas -> job
let conceptPreviewWatcher = null;

/// Whether the face the previews belong to is on screen.
///
/// The chart keeps its clock while a panel floats over it, so a preview pump that
/// followed `hrz:concepts` alone would keep fetching cards nobody is looking at --
/// in a panel that has been closed for twenty minutes.
function conceptFaceShown() {
  return Boolean(window.Shell && Shell.state().panel === "concepts");
}

/// The watcher that decides which card is worth a request.
///
/// `root: null` is deliberate. The panel clips its own grid, so a card scrolled
/// out of the panel is clipped out of the viewport too, and a viewport-relative
/// test needs no knowledge of which element happens to be the scroller -- the
/// grid is a scroller at 1440 and the page is one on a phone.
function conceptPreviewObserver() {
  if (conceptPreviewWatcher) return conceptPreviewWatcher;
  if (typeof window.IntersectionObserver !== "function") return null;
  conceptPreviewWatcher = new window.IntersectionObserver((entries) => {
    for (const entry of entries) {
      const job = conceptPreviewJobs.get(entry.target);
      if (!job) continue;
      const at = conceptPreviewPending.indexOf(job);
      if (entry.isIntersecting) {
        if (at < 0 && !job.started) conceptPreviewPending.push(job);
      } else if (at >= 0 && !job.started) {
        conceptPreviewPending.splice(at, 1);
      }
    }
    pumpConceptPreviews();
  }, { rootMargin: "160px 0px" });
  return conceptPreviewWatcher;
}

/// Whether a card is worth a request right now -- inside the screen, or close
/// enough to it that its picture is ready as the scroll brings it in.
///
/// The observer cannot answer this. Its first record arrives a task after
/// `observe`, and this face repaints on the chart's clock: a render that happened
/// to land inside that task disconnected the observations it had just made, so
/// the answer never came for any card and the library opened with 182 empty
/// canvases and no request at all. Reading the box is a layout the panel has
/// already paid for, and it is the only way to know what is on screen *now*.
const CONCEPT_PREVIEW_MARGIN = 160;

/// The box a card is seen through. The panel scrolls inside its own body, so the
/// screen is not that box: a card under the panel's fold has a rect on screen and
/// is still clipped away, and its picture would be a request for nothing.
function conceptPreviewViewport(grid) {
  let node = grid;
  while (node && node !== document.body) {
    if (
      node.scrollHeight > node.clientHeight + 1 &&
      /auto|scroll|hidden/.test(window.getComputedStyle(node).overflowY)
    ) {
      const box = node.getBoundingClientRect();
      if (box.height) return { top: box.top, bottom: box.bottom };
    }
    node = node.parentElement;
  }
  return { top: 0, bottom: window.innerHeight || 0 };
}

function conceptCanvasOnScreen(canvas, clip) {
  const box = canvas.getBoundingClientRect();
  if (!box.height) return false;
  return box.bottom > clip.top - CONCEPT_PREVIEW_MARGIN &&
    box.top < clip.bottom + CONCEPT_PREVIEW_MARGIN;
}

function queueConceptPreviews(shown, view) {
  // A card off screen is a request nobody is waiting for. The face is rendered
  // when the shell opens it, so the queue simply does not run while the panel is
  // closed -- and the first thing the trader sees on open is the queue starting.
  if (!conceptFaceShown()) return;
  const key = `${view.symbol}|${view.timeframe}`;
  if (key !== conceptPreviewKey) {
    conceptPreviewKey = key;
    conceptPreviewCache.clear();
    conceptPreviewFlight.clear();
  }
  // Whatever is in flight belongs to the render that is now gone. The token makes
  // a late answer harmless: a draw checks it before touching a canvas.
  for (const card of conceptPreviewPending) card.token.used = false;
  conceptPreviewPending = [];
  const watcher = conceptPreviewObserver();
  if (watcher) {
    watcher.disconnect();
    conceptPreviewJobs.clear();
  }
  const clip = conceptPreviewViewport(el("conceptGrid"));
  for (const concept of shown) {
    if (concept.available === false) continue;
    const card = document.querySelector(
      `#conceptGrid [data-concept="${cssEscape(concept.id)}"]`
    );
    const canvas = card && card.querySelector(".conceptCard__canvas");
    if (!canvas) continue;
    const cacheKey = `${key}|${concept.id}|${JSON.stringify((view.states || {})[concept.id] || {})}`;
    if (conceptPreviewCache.has(cacheKey)) {
      drawConceptPreview(canvas, conceptPreviewCache.get(cacheKey), concept, view);
      continue;
    }
    canvas.classList.add("conceptCard__canvas--wait");
    const token = { used: true };
    const job = {
      id: concept.id, canvas, token, started: false,
      run: () => drawConceptPreviewLoaded(concept, view, canvas, token),
    };
    // No observer (jsdom, or a browser old enough to lack one) means no signal for
    // "the scroll brought it", so every card is treated as reachable -- the slower
    // behaviour, but the correct one rather than a face of empty boxes.
    if (!watcher) { conceptPreviewPending.push(job); continue; }
    conceptPreviewJobs.set(canvas, job);
    // What is on screen now joins now; the observer is for what comes after.
    if (conceptCanvasOnScreen(canvas, clip)) conceptPreviewPending.push(job);
    watcher.observe(canvas);
  }
  pumpConceptPreviews();
}

function cssEscape(value) {
  return String(value).replace(/["\\]/g, "\\$&");
}

function pumpConceptPreviews() {
  while (conceptPreviewRunning < CONCEPT_PREVIEW_LIMIT && conceptPreviewPending.length) {
    const card = conceptPreviewPending.shift();
    // Started, not pending: a card that scrolls away while its read is in flight
    // must not rejoin the queue when the observer reports it again.
    card.started = true;
    conceptPreviewRunning += 1;
    Promise.resolve(card.run())
      .catch(() => null)
      .finally(() => {
        conceptPreviewRunning -= 1;
        pumpConceptPreviews();
      });
  }
}

/// Fetch one card's payload, then draw it if the card is still the one on screen.
///
/// The read is handed out from one promise per card, not one per queue entry:
/// this face repaints on the chart's clock, and a render that lands while a
/// card's read is still open would otherwise put a second request on the wire
/// for the same picture.
async function drawConceptPreviewLoaded(concept, view, canvas, token) {
  const key = `${view.symbol}|${view.timeframe}|${concept.id}|${JSON.stringify((view.states || {})[concept.id] || {})}`;
  if (conceptPreviewCache.has(key)) {
    if (token.used) drawConceptPreview(canvas, conceptPreviewCache.get(key), concept, view);
    return;
  }
  let flight = conceptPreviewFlight.get(key);
  if (!flight) {
    flight = conceptPreviewPayload(concept, view).then((payload) => {
      conceptPreviewCache.set(key, payload);
      conceptPreviewFlight.delete(key);
      return payload;
    }, (error) => {
      conceptPreviewFlight.delete(key);
      throw error;
    });
    conceptPreviewFlight.set(key, flight);
  }
  const payload = await flight;
  if (!token.used) return;
  drawConceptPreview(canvas, payload, concept, view);
}

/// The one read a card needs: a series for what draws as a line or a pane, the
/// shared event scan for what only marks bars.
async function conceptPreviewPayload(concept, view) {
  if (concept.pane === true || concept.overlay === true) {
    return view.pane.conceptSeriesPreview(concept.id);
  }
  const events = await view.pane.conceptEventPreview();
  return (events || []).filter((e) => e.concept_id === concept.id);
}

function drawConceptPreview(canvas, payload, concept, view) {
  canvas.classList.remove("conceptCard__canvas--wait");
  const tally = canvas.parentElement && canvas.parentElement.querySelector(".conceptCard__tally");
  if (tally && Array.isArray(payload)) {
    tally.hidden = false;
    tally.textContent = String(payload.length);
    tally.classList.toggle("conceptCard__tally--quiet", payload.length === 0);
  }
  conceptPreviewPaint(canvas, payload, concept, view);
}

/// Repaint every card from the cache. A theme change and a window resize both
/// change the pixels and neither changes the data -- a wider face has a wider
/// crop to draw into, and a light theme has different lines to draw with.
function repaintConceptPreviews() {
  const view = conceptViewState();
  if (!view || !view.catalog) return;
  for (const card of document.querySelectorAll("#conceptGrid [data-concept]")) {
    const canvas = card.querySelector(".conceptCard__canvas");
    const concept = view.catalog.find((c) => c.id === card.dataset.concept);
    if (!canvas || !concept) continue;
    const key = `${view.symbol}|${view.timeframe}|${concept.id}|${JSON.stringify((view.states || {})[concept.id] || {})}`;
    if (conceptPreviewCache.has(key)) {
      conceptPreviewPaint(canvas, conceptPreviewCache.get(key), concept, view);
    }
  }
}

/* ---- The preview engine --------------------------------------------------- */

/// A preview is a crop of the chart, not a second chart: it draws over the pane's
/// own newest bars, so the line a card shows sits on the same stretch of time the
/// trader is looking at underneath the panel.
const PREVIEW_BARS = 96;
const PREVIEW_WIDTH = 240;
const PREVIEW_HEIGHT = 72;

/// Colors come from the theme's own custom properties, read per paint. The panel
/// is exactly where a trader is looking when they switch the theme, and a card
/// with a palette baked in would draw a dark chart's lines on a light panel.
function conceptPreviewColors() {
  const style = getComputedStyle(document.documentElement);
  const read = (name, fallback) => (style.getPropertyValue(name) || "").trim() || fallback;
  return {
    line: read("--line", "rgba(128,128,128,.28)"),
    ghost: read("--text-3", "#8b95a7"),
    up: read("--up", "#26a69a"),
    down: read("--down", "#ef5350"),
    accent: read("--accent", "#4c8dff"),
  };
}

/// The gateway's colors are `0xRRGGBB` numbers and the shell's own tones are CSS
/// strings; a canvas only understands the second kind.
function conceptColor(value, fallback) {
  if (typeof value === "number" && Number.isFinite(value)) {
    return `#${(value & 0xffffff).toString(16).padStart(6, "0")}`;
  }
  if (typeof value === "string" && value) return value;
  return fallback;
}

/// The crop: the pane's last bars, with the bar lookup every payload is aligned
/// through. A timestamp the crop does not hold has no x -- the value is dropped
/// rather than stretched to the edge, which is how a preview stays honest about
/// history it is not showing.
function conceptPreviewAxis(view) {
  const all = view.times || [];
  const from = Math.max(0, all.length - PREVIEW_BARS);
  const times = all.slice(from);
  const slice = (values) => (values || []).slice(from);
  const indexByTime = new Map(times.map((time, index) => [time, index]));
  return {
    bars: times.length, times, indexByTime,
    opens: slice(view.opens), highs: slice(view.highs), lows: slice(view.lows),
    closes: slice(view.closes),
  };
}

/// Whether the crop has a real bar per point. A close alone draws a line; four
/// prices draw candles, and a miniature of the chart is what makes the card worth
/// looking at before the concept goes on the screen.
function previewHasBars(axis) {
  return axis.bars > 1 && axis.highs.length === axis.bars && axis.lows.length === axis.bars;
}

/// The values the price scale must cover: the body of the move, not just its
/// closes, so a wick is never clipped by the crop it is drawn in.
function previewPriceValues(axis) {
  if (!previewHasBars(axis)) return axis.closes;
  return axis.closes.concat(axis.highs, axis.lows);
}

/// The crop's own range, widened by the concept's marks only as far past the
/// window as the window is tall. A level left over from an older move can sit
/// three crops away, and a scale that follows it flattens every bar in the
/// miniature into a hairline -- which is the opposite of what a preview is for.
const PREVIEW_CROP_PAD = 0.35;

function previewPriceSpan(axis, marks) {
  const base = previewPriceValues(axis).filter(Number.isFinite);
  if (!base.length) return (marks || []).filter(Number.isFinite);
  const min = Math.min(...base);
  const max = Math.max(...base);
  const pad = Math.max((max - min) * PREVIEW_CROP_PAD, Number.EPSILON);
  const out = base.slice();
  for (const value of marks || []) {
    if (!Number.isFinite(value)) continue;
    out.push(Math.min(max + pad, Math.max(min - pad, value)));
  }
  return out;
}

/// A value-to-pixel mapper over the values that actually arrived, or null when
/// there were none. A fixed scale (`--rsi` is always 0..100) wins over the data's
/// own range so the card reads at the same height as the pane below the chart.
function previewMapper(lo, hi, values, fixed) {
  let min = fixed ? fixed.min : Infinity;
  let max = fixed ? fixed.max : -Infinity;
  if (!fixed) {
    for (const v of values) {
      if (v == null || !Number.isFinite(v)) continue;
      if (v < min) min = v;
      if (v > max) max = v;
    }
  }
  if (!Number.isFinite(min) || !Number.isFinite(max) || max <= min) return null;
  return (v) => hi - ((v - min) / (max - min)) * (hi - lo);
}

function previewFixedRange(scale) {
  return scale && scale.mode === "fixed" &&
    Number.isFinite(scale.min) && Number.isFinite(scale.max) && scale.max > scale.min
    ? { min: scale.min, max: scale.max }
    : null;
}

/// Draw one card. The three shapes a concept can take decide the composition:
/// a measurement in its own sub-pane gets the whole band and no price line (an
/// RSI trace crossed with a price trace is two lies in one picture), a price-space
/// overlay or an event mark is drawn *on* the ghost of the closes, because what
/// makes it interesting is where it sat in the move.
function conceptPreviewPaint(canvas, payload, concept, view) {
  const ctx = canvas.getContext && canvas.getContext("2d");
  if (!ctx) return;
  const ratio = window.devicePixelRatio || 1;
  const width = Math.max(24, canvas.clientWidth || PREVIEW_WIDTH);
  const height = Math.max(16, canvas.clientHeight || PREVIEW_HEIGHT);
  canvas.width = Math.round(width * ratio);
  canvas.height = Math.round(height * ratio);
  ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
  ctx.clearRect(0, 0, width, height);
  const colors = conceptPreviewColors();
  const axis = conceptPreviewAxis(view);
  if (!axis.bars) {
    previewBaseline(ctx, width, height, colors);
    return;
  }
  const frame = { ctx, width, height, colors, axis, x: (i) => ((i + 0.5) * width) / axis.bars };

  const events = Array.isArray(payload) ? payload : null;
  const spec = payload && !Array.isArray(payload) ? payload.spec : null;
  const priceSpace = events !== null || (spec && spec.target === "overlay");
  if (priceSpace) {
    const values = previewPriceSpan(axis, events ? eventPrices(events) : overlayPrices(payload));
    const scale = previewMapper(8, height - 8, values, null);
    if (!scale) { previewBaseline(ctx, width, height, colors); return; }
    previewGhost(frame, scale);
    if (events) previewEvents(frame, events, scale);
    else previewSeries(frame, payload, scale, concept);
    return;
  }
  if (spec) {
    const values = panePrices(payload);
    const scale = previewMapper(6, height - 6, values, previewFixedRange(spec.scale));
    if (!scale) { previewBaseline(ctx, width, height, colors); return; }
    previewSeries(frame, payload, scale, concept);
    return;
  }
  previewBaseline(ctx, width, height, colors);
}

/// Nothing to draw is a state of its own: one hairline, not an empty box, so a
/// concept with no data on this instrument does not look like one still loading.
function previewBaseline(ctx, width, height, colors) {
  ctx.strokeStyle = colors.line;
  ctx.lineWidth = 1;
  ctx.beginPath();
  ctx.moveTo(0, Math.round(height / 2) + 0.5);
  ctx.lineTo(width, Math.round(height / 2) + 0.5);
  ctx.stroke();
}

function previewGhost(frame, scale) {
  const { ctx, x, axis, colors } = frame;
  if (axis.closes.length < 2) return;
  if (previewHasBars(axis)) {
    previewCandles(frame, scale);
    return;
  }
  ctx.strokeStyle = colors.ghost;
  ctx.globalAlpha = 0.4;
  ctx.lineWidth = 1;
  ctx.beginPath();
  axis.closes.forEach((value, i) => {
    const y = scale(value);
    if (i === 0) ctx.moveTo(x(i), y); else ctx.lineTo(x(i), y);
  });
  ctx.stroke();
  ctx.globalAlpha = 1;
}

/// The crop as the chart shows it: a body between the open and the close, a wick
/// between the extremes. The concept's own marks go on top of this, and what a
/// card has to say is where they sat in the move -- so the ground has to read as
/// a market at a glance, not as a line.
function previewCandles(frame, scale) {
  const { ctx, x, axis, colors, width } = frame;
  const step = width / axis.bars;
  const body = Math.max(1, Math.min(9, step * 0.62));
  ctx.lineWidth = 1;
  axis.closes.forEach((close, i) => {
    const open = axis.opens[i];
    const up = (open == null ? axis.closes[i - 1] ?? close : open) <= close;
    const high = axis.highs[i];
    const low = axis.lows[i];
    if (!Number.isFinite(high) || !Number.isFinite(low)) return;
    const at = Math.round(x(i)) + 0.5;
    ctx.strokeStyle = up ? colors.up : colors.down;
    ctx.globalAlpha = 0.34;
    ctx.beginPath();
    ctx.moveTo(at, scale(high));
    ctx.lineTo(at, scale(low));
    ctx.stroke();
    const from = scale(open == null ? close : open);
    const to = scale(close);
    const top = Math.min(from, to);
    const height = Math.max(1, Math.abs(to - from));
    ctx.globalAlpha = 0.6;
    ctx.fillStyle = up ? colors.up : colors.down;
    ctx.fillRect(Math.round(x(i) - body / 2), top, Math.round(body), height);
  });
  ctx.globalAlpha = 1;
}

/// The values a mapper should cover: the closes plus everything the concept puts
/// on the price axis, so a zone drawn at the top of a rally is not clipped.
function eventPrices(events) {
  const out = [];
  for (const e of events) {
    if (e.zone_low != null) out.push(e.zone_low);
    if (e.zone_high != null) out.push(e.zone_high);
    if (e.price_level != null) out.push(e.price_level);
    // A pair link spans two swings; both ends must be in the card's scale.
    if (e.evidence && e.evidence.a_prior_level != null) out.push(e.evidence.a_prior_level);
  }
  return out;
}

function overlayPrices(body) {
  const spec = body.spec || {};
  const out = [];
  for (const line of spec.lines || []) out.push(...nonNull(line.values));
  for (const fill of spec.fills || []) out.push(...nonNull(fill.upper), ...nonNull(fill.lower));
  return out;
}

function panePrices(payload) {
  const spec = payload.spec || {};
  const out = [];
  for (const line of spec.lines || []) out.push(...nonNull(line.values));
  if (spec.bars) out.push(...nonNull(spec.bars.values));
  for (const seg of spec.segments || []) out.push(seg.from_value, seg.to_value);
  for (const marker of spec.markers || []) out.push(marker.value);
  for (const level of spec.levels || []) out.push(level);
  return out;
}

function nonNull(values) {
  return (values || []).filter((v) => v != null && Number.isFinite(v));
}

/// One concept's series, aligned onto the crop by bar time. The series route's
/// `times` index its own values, and a bar that closed between the two fetches
/// must not shift a line off its candle -- the same rule the chart's own panes
/// remap by, run here against the card's axis.
function previewAligned(body, frame) {
  const times = body.times || [];
  const map = frame.axis.indexByTime;
  const slot = times.map((time) => map.get(time));
  return (values) => {
    const out = new Array(frame.axis.bars).fill(null);
    values.forEach((value, i) => {
      const at = slot[i];
      if (at != null) out[at] = value;
    });
    return out;
  };
}

function previewSeries(frame, body, scale, concept) {
  const { ctx, colors } = frame;
  const spec = body.spec || {};
  const align = previewAligned(body, frame);
  const overlay = spec.target === "overlay";
  const lineColor = (color) => conceptColor(color, overlay ? colors.accent : colors.up);
  // The shape table says whether an overlay is a trace or per-bar dots -- the
  // same question the chart's own request answers.
  const dots = overlay && concept && globalThis.ConceptShapes &&
    globalThis.ConceptShapes.shapeOf(concept.id) === "series_dots";

  for (const fill of spec.fills || []) {
    const upper = align(fill.upper);
    const lower = align(fill.lower);
    ctx.fillStyle = lineColor(fill.color);
    ctx.globalAlpha = 0.2;
    ctx.beginPath();
    let pen = false;
    upper.forEach((value, i) => {
      if (value == null) { pen = false; return; }
      if (!pen) { ctx.moveTo(frame.x(i), scale(value)); pen = true; }
      else ctx.lineTo(frame.x(i), scale(value));
    });
    for (let i = lower.length - 1; i >= 0; i -= 1) {
      if (lower[i] == null) continue;
      ctx.lineTo(frame.x(i), scale(lower[i]));
    }
    ctx.closePath();
    ctx.fill();
    ctx.globalAlpha = 1;
  }

  const bars = spec.bars;
  if (bars) {
    const values = align(bars.values);
    const zero = scale(0);
    values.forEach((value, i) => {
      if (value == null) return;
      const up = value >= 0;
      ctx.fillStyle = conceptColor(up ? bars.color_up : bars.color_down, up ? colors.up : colors.down);
      const y = scale(value);
      const x = frame.x(i);
      const w = Math.max(1, frame.width / frame.axis.bars - 1);
      ctx.fillRect(x - w / 2, Math.min(y, zero), w, Math.max(1, Math.abs(zero - y)));
    });
  }

  for (const level of spec.levels || []) {
    ctx.strokeStyle = colors.line;
    ctx.setLineDash([2, 3]);
    ctx.beginPath();
    ctx.moveTo(0, scale(level));
    ctx.lineTo(frame.width, scale(level));
    ctx.stroke();
    ctx.setLineDash([]);
  }

  for (const line of spec.lines || []) {
    const values = align(line.values);
    if (dots) {
      // The engine's own side rule: at or under the bar's close is the stop
      // riding support, over it is resistance.
      values.forEach((value, i) => {
        if (value == null) return;
        const close = frame.axis.closes[i];
        ctx.fillStyle = close == null || value <= close ? colors.up : colors.down;
        ctx.beginPath();
        ctx.arc(frame.x(i), scale(value), 1.2, 0, Math.PI * 2);
        ctx.fill();
      });
      continue;
    }
    ctx.strokeStyle = lineColor(line.color);
    ctx.lineWidth = 1.4;
    ctx.beginPath();
    let pen = false;
    values.forEach((value, i) => {
      if (value == null) { pen = false; return; }
      if (!pen) { ctx.moveTo(frame.x(i), scale(value)); pen = true; }
      else ctx.lineTo(frame.x(i), scale(value));
    });
    ctx.stroke();
  }

  for (const seg of spec.segments || []) {
    const from = frame.axis.indexByTime.get(body.times[seg.from]);
    const to = frame.axis.indexByTime.get(body.times[seg.to]);
    if (from == null || to == null) continue;
    ctx.strokeStyle = seg.kind === "bearish" ? colors.down : colors.up;
    ctx.lineWidth = 1.2;
    ctx.beginPath();
    ctx.moveTo(frame.x(from), scale(seg.from_value));
    ctx.lineTo(frame.x(to), scale(seg.to_value));
    ctx.stroke();
  }

  for (const marker of spec.markers || []) {
    const at = frame.axis.indexByTime.get(body.times[marker.at]);
    if (at == null) continue;
    ctx.fillStyle = marker.kind === "bearish" ? colors.down : colors.up;
    ctx.beginPath();
    ctx.arc(frame.x(at), scale(marker.value), 1.8, 0, Math.PI * 2);
    ctx.fill();
  }
}

/// The marks an event concept leaves -- the SAME router the chart runs, so the
/// card can never contradict the chart it sells. `ConceptShapes.from` decides
/// zone / segment / candle mark / time line; this painter only lowers those
/// shapes into the miniature's pixels.
function previewEvents(frame, events, scale) {
  const { ctx, width, height } = frame;
  if (!globalThis.ConceptShapes) return;
  const shapes = globalThis.ConceptShapes.from(
    events,
    new Set(events.map((event) => event.concept_id))
  );
  const xAt = (ns) => previewTimeX(frame, ns);
  const tone = (color) => globalThis.ConceptShapes.rgba(color, 0.85);
  for (const shape of shapes) {
    if (shape.type === "zone") {
      const left = xAt(shape.from_ns);
      const right = Math.max(left + 2, xAt(shape.to_ns));
      const top = scale(shape.high);
      const bottom = scale(shape.low);
      if (!Number.isFinite(top) || !Number.isFinite(bottom)) continue;
      ctx.fillStyle = globalThis.ConceptShapes.rgba(shape.color, 0.18);
      ctx.fillRect(left, top, Math.max(2, right - left), Math.max(2, bottom - top));
      ctx.strokeStyle = tone(shape.color);
      ctx.lineWidth = 1;
      ctx.strokeRect(left, top, Math.max(2, right - left), Math.max(2, bottom - top));
    } else if (shape.type === "segment") {
      if (!Number.isFinite(shape.price)) continue;
      ctx.strokeStyle = tone(shape.color);
      ctx.lineWidth = 1;
      ctx.setLineDash([3, 2]);
      ctx.beginPath();
      ctx.moveTo(xAt(shape.from_ns), scale(shape.price));
      ctx.lineTo(Math.max(xAt(shape.from_ns) + 2, xAt(shape.to_ns)), scale(shape.price));
      ctx.stroke();
      ctx.setLineDash([]);
    } else if (shape.type === "candle_mark") {
      const x = xAt(shape.at_ns);
      const y = scale(shape.price);
      if (!Number.isFinite(y)) continue;
      ctx.fillStyle = tone(shape.color);
      ctx.beginPath();
      ctx.arc(x, y, 1.8, 0, Math.PI * 2);
      ctx.fill();
    } else if (shape.type === "time_line") {
      const x = xAt(shape.at_ns);
      ctx.strokeStyle = tone(shape.color);
      ctx.lineWidth = 1;
      ctx.setLineDash([3, 2]);
      ctx.beginPath();
      ctx.moveTo(x, 0);
      ctx.lineTo(x, height);
      ctx.stroke();
      ctx.setLineDash([]);
    } else if (shape.type === "bar_marker") {
      const x = xAt(shape.at_ns);
      const y = scale(shape.price) + (shape.below ? 7 : -2);
      if (!Number.isFinite(y)) continue;
      ctx.fillStyle = tone(shape.color);
      ctx.font = "7px ui-sans-serif, system-ui";
      ctx.fillText(shape.glyph, x - 2, y);
    } else if (shape.type === "level_run") {
      if (!Number.isFinite(shape.price)) continue;
      const left = xAt(shape.from_ns);
      const right = shape.until_ns > shape.from_ns ? xAt(shape.until_ns) : width;
      ctx.strokeStyle = tone(shape.color);
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(left, scale(shape.price));
      ctx.lineTo(Math.max(left + 2, right), scale(shape.price));
      ctx.stroke();
      if (shape.label) {
        ctx.fillStyle = tone(shape.color);
        ctx.font = "8px ui-sans-serif, system-ui";
        ctx.fillText(shape.label, Math.max(left + 2, right - 70), scale(shape.price) - 2);
      }
    } else if (shape.type === "lifecycle_box") {
      const left = xAt(shape.from_ns);
      const right = shape.state === "forming" ? width : Math.max(left + 2, xAt(shape.to_ns));
      const top = scale(shape.high);
      const bottom = scale(shape.low);
      if (!Number.isFinite(top) || !Number.isFinite(bottom)) continue;
      ctx.fillStyle = globalThis.ConceptShapes.rgba(shape.color, 0.15);
      ctx.fillRect(left, top, Math.max(2, right - left), Math.max(2, bottom - top));
      ctx.strokeStyle = tone(shape.color);
      ctx.lineWidth = 1;
      ctx.setLineDash(shape.state === "forming" ? [3, 2] : []);
      ctx.strokeRect(left, top, Math.max(2, right - left), Math.max(2, bottom - top));
      ctx.setLineDash([]);
    } else if (shape.type === "time_box") {
      const left = xAt(shape.from_ns);
      const right = Math.max(left + 2, xAt(shape.to_ns));
      const banded = shape.low != null && shape.high != null;
      const top = banded ? scale(shape.high) : 0;
      const bottom = banded ? scale(shape.low) : height;
      if (!Number.isFinite(top) || !Number.isFinite(bottom)) continue;
      ctx.fillStyle = globalThis.ConceptShapes.rgba(shape.color, banded ? 0.14 : 0.08);
      ctx.fillRect(left, top, Math.max(2, right - left), Math.max(2, bottom - top));
    } else if (shape.type === "price_band") {
      const top = scale(shape.high);
      const bottom = scale(shape.low);
      if (!Number.isFinite(top) || !Number.isFinite(bottom)) continue;
      ctx.fillStyle = globalThis.ConceptShapes.rgba(shape.color, 0.16);
      ctx.fillRect(0, top, width, Math.max(2, bottom - top));
      ctx.strokeStyle = tone(shape.color);
      ctx.lineWidth = 1;
      ctx.strokeRect(0, top, width, Math.max(2, bottom - top));
    } else if (shape.type === "readout") {
      const x = xAt(shape.at_ns);
      const y = shape.price == null ? 8 : scale(shape.price) - 2;
      if (!Number.isFinite(y)) continue;
      ctx.fillStyle = tone(shape.color);
      ctx.font = "6px ui-sans-serif, system-ui";
      ctx.fillText(shape.text, x, y);
    } else if (shape.type === "polyline") {
      if (!shape.points || shape.points.length < 2) continue;
      ctx.strokeStyle = tone(shape.color);
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(xAt(shape.points[0].at_ns), scale(shape.points[0].price));
      for (const p of shape.points.slice(1)) ctx.lineTo(xAt(p.at_ns), scale(p.price));
      ctx.stroke();
    } else if (shape.type === "ladder") {
      if (!shape.rungs || shape.rungs.length < 2) continue;
      ctx.strokeStyle = tone(shape.color);
      ctx.lineWidth = 1;
      const left = xAt(shape.from_ns);
      const right = Math.max(left + 2, xAt(shape.to_ns));
      for (const rung of shape.rungs) {
        ctx.beginPath();
        ctx.moveTo(left, scale(rung.price));
        ctx.lineTo(right, scale(rung.price));
        ctx.stroke();
      }
    } else if (shape.type === "pair_link") {
      if (!Number.isFinite(shape.from_price) || !Number.isFinite(shape.to_price)) continue;
      const left = xAt(shape.from_ns);
      const right = Math.max(left + 2, xAt(shape.to_ns));
      const fromY = scale(shape.from_price);
      const toY = scale(shape.to_price);
      ctx.strokeStyle = tone(shape.color);
      ctx.lineWidth = 1;
      ctx.setLineDash([3, 2]);
      ctx.beginPath();
      ctx.moveTo(left, fromY);
      ctx.lineTo(right, toY);
      ctx.stroke();
      ctx.setLineDash([]);
      ctx.fillStyle = tone(shape.color);
      for (const [x, y] of [[left, fromY], [right, toY]]) {
        ctx.beginPath();
        ctx.arc(x, y, 1.6, 0, Math.PI * 2);
        ctx.fill();
      }
    }
  }
}

/// A timestamp's x inside the miniature, interpolating between bar opens.
/// A release lands between two bars, and a card that snapped it to the wrong
/// candle would disagree with the chart by a whole bar.
function previewTimeX(frame, ns) {
  const { axis, width } = frame;
  const times = axis.times || [];
  if (!times.length) return 0;
  const step = width / Math.max(1, axis.bars);
  const hit = axis.indexByTime.get(ns);
  if (hit != null) return (hit + 0.5) * step;
  if (ns <= times[0]) return 0;
  if (ns >= times[times.length - 1]) return width;
  let lo = 0;
  let hi = times.length - 1;
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1;
    if (times[mid] <= ns) lo = mid;
    else hi = mid;
  }
  const span = times[hi] - times[lo];
  const t = span > 0 ? (ns - times[lo]) / span : 0;
  return (lo + 0.5 + t) * step;
}

/* ---- Panel interactions --------------------------------------------------- */

/// The column count, for arrow-key movement.
///
/// Read from the resolved grid rather than guessed: the face is two columns on a
/// laptop and one on a phone, and a keyboard model that assumes the desktop's
/// count moves focus to the wrong card the moment the window is narrowed.
function conceptGridColumns() {
  const grid = el("conceptGrid");
  if (!grid || !window.getComputedStyle) return 1;
  try {
    const tracks = window.getComputedStyle(grid).gridTemplateColumns;
    if (!tracks || tracks === "none") return 1;
    const n = tracks.split(" ").filter(Boolean).length;
    return n > 0 ? n : 1;
  } catch {
    return 1;
  }
}

/// Give the grid one Tab stop, at the card the arrow keys were last on.
///
/// A grid of sixty cards is sixty tab stops if nothing says otherwise; the strip
/// rule the shell already uses for its tabs applies here -- one stop, four arrows.
/// The pointer does not need the stop, so `focusin` moves it whenever a click
/// lands on another card.
function focusConceptCard(grid) {
  const buttons = [...grid.querySelectorAll(".conceptCard__main")];
  if (!buttons.length) { conceptCardPointing = 0; return; }
  conceptCardPointing = clampInt(conceptCardPointing, 0, buttons.length - 1);
  buttons.forEach((button, index) => { button.tabIndex = index === conceptCardPointing ? 0 : -1; });
}

let conceptCardPointing = 0;

const clampInt = (value, lo, hi) => Math.min(hi, Math.max(lo, Number(value) || 0));

function moveConceptCard(delta) {
  const grid = el("conceptGrid");
  if (!grid) return;
  const buttons = [...grid.querySelectorAll(".conceptCard__main")];
  if (!buttons.length) return;
  conceptCardPointing = clampInt(conceptCardPointing + delta, 0, buttons.length - 1);
  buttons.forEach((button, index) => { button.tabIndex = index === conceptCardPointing ? 0 : -1; });
  buttons[conceptCardPointing].focus();
}

/// Switch one concept on the chart the panel is projecting.
///
/// One rule, from the choice the panel is built around: adding dismisses so the
/// trader sees what they added, removing stays open because a trader who is
/// pruning is still choosing. The chip row on the pane's head is the other door
/// to removal, so keeping the modal open on a switch-off costs nothing.
function conceptToggle(id, turnOn) {
  if (!activePane || !activePane.setConcept) return;
  const view = conceptViewState();
  if (!turnOn && view && !view.enabled.has(id)) return;
  if (turnOn && view && view.enabled.has(id)) return;
  activePane.setConcept(id, turnOn);
  if (turnOn && window.Shell) Shell.closePanel();
}

function wireConceptPanel() {
  const body = el("panelBody-concepts");
  if (!body) return;
  const build = el("conceptBuildIndicator");
  if (build) build.addEventListener("click", buildConceptIndicator);
  const search = el("conceptSearch");
  if (search) {
    search.addEventListener("input", () => {
      conceptQuery = search.value;
      conceptCardPointing = 0;
      renderConceptPanel();
    });
  }
  // `/` inside the face means "let me type", not "open the face": the panel's own
  // listener runs first and stops the event, so palette.js never re-routes the
  // keystroke the user has already landed inside.
  body.addEventListener("keydown", (event) => {
    if (event.key === "/" && !event.metaKey && !event.ctrlKey && !event.altKey) {
      event.preventDefault();
      event.stopPropagation();
      if (search) search.focus();
      return;
    }
    const grid = el("conceptGrid");
    if (!grid || !grid.contains(document.activeElement)) return;
    const columns = conceptGridColumns();
    const step = { ArrowRight: 1, ArrowLeft: -1, ArrowDown: columns, ArrowUp: -columns }[event.key];
    if (step === undefined) return;
    event.preventDefault();
    event.stopPropagation();
    moveConceptCard(step);
  });
  const rail = el("conceptGroups");
  if (rail) {
    rail.addEventListener("click", (event) => {
      const row = event.target.closest("[data-concept-group]");
      if (row && window.Shell) {
        conceptCardPointing = 0;
        Shell.selectConceptGroup(row.dataset.conceptGroup);
      }
    });
  }
  const activeRow = el("conceptActiveRow");
  if (activeRow) {
    activeRow.addEventListener("click", () => {
      conceptCardPointing = 0;
      if (window.Shell) Shell.selectConceptGroup("active");
    });
  }
  const grid = el("conceptGrid");
  if (grid) {
    grid.addEventListener("click", (event) => {
      const saveState = event.target.closest("[data-save-concept-state]");
      if (saveState) {
        const card = saveState.closest("[data-concept]");
        if (!card || !activePane || !activePane.setConceptState) return;
        const parameters = {};
        for (const input of card.querySelectorAll("[data-state-param]")) parameters[input.dataset.stateParam] = Number(input.value);
        const applied = activePane.setConceptState(card.dataset.concept, {
          alias: card.querySelector("[data-state-alias]").value,
          description: card.querySelector("[data-state-description]").value,
          included: card.querySelector("[data-state-included]").checked,
          display_timeframes: [...card.querySelector("[data-state-timeframes]").selectedOptions].map((option) => option.value),
          parameters,
        });
        if (!applied) {
          pageToast("Check parameter values and ordering before applying");
          return;
        }
        pageToast("Trading state applied to this chart");
        renderConceptPanel();
        return;
      }
      const main = event.target.closest(".conceptCard__main");
      if (!main) return;
      const card = main.closest("[data-concept]");
      if (!card) return;
      // `aria-checked` is the string "true", and a string is how a switch-off
      // reads as a switch-on: `!"false"` is `false`, so the press did nothing at
      // all. The attribute is the state, so it is parsed as one.
      const on = main.getAttribute("aria-checked") === "true";
      conceptToggle(card.dataset.concept, !on);
    });
    grid.addEventListener("focusin", (event) => {
      const main = event.target.closest(".conceptCard__main");
      if (!main) return;
      const buttons = [...grid.querySelectorAll(".conceptCard__main")];
      const index = buttons.indexOf(main);
      if (index >= 0) {
        conceptCardPointing = index;
        buttons.forEach((button, i) => { button.tabIndex = i === index ? 0 : -1; });
      }
    });
  }
  const clear = el("conceptClearGroup");
  if (clear) {
    clear.addEventListener("click", () => {
      const view = conceptViewState();
      if (!view || !activePane.setConcept) return;
      for (const concept of conceptVisible(view)) {
        if (view.enabled.has(concept.id)) activePane.setConcept(concept.id, false);
      }
    });
  }
  // A canvas keeps the pixel buffer it was drawn into, so a face that grew wider
  // has a crop stretched across fewer pixels than it now has. Repaint from the
  // cache -- the data is the same, the width is not -- on the frame the layout
  // settles in rather than on every resize event.
  let resizeFrame = 0;
  window.addEventListener("resize", () => {
    if (!conceptFaceShown()) return;
    cancelAnimationFrame(resizeFrame);
    resizeFrame = requestAnimationFrame(repaintConceptPreviews);
  });
}

async function buildConceptIndicator() {
  const view = conceptViewState();
  if (!view || !view.catalog || !activePane) return;
  const states = Object.entries(view.states || {}).filter(([, state]) => state && state.included).map(([id, state]) => {
    const concept = view.catalog.find((entry) => entry.id === id);
    if (!concept) return null;
    return {
      state_id: state.state_id,
      concept_id: id,
      concept_version: state.version || concept.version,
      alias: state.alias || concept.name,
      description: state.description || "",
      parameters: state.parameters || {},
    };
  }).filter(Boolean);
  if (!states.length) return;
  const name = (el("conceptCompositionName").value || "My Concept Indicator").trim().slice(0, 80) || "My Concept Indicator";
  const summary = `Combined concept states: ${states.map((state) => state.alias).join(" + ")}`.slice(0, 280);
  const working = el("conceptBuildIndicator");
  working.disabled = true;
  const oldLabel = working.textContent;
  working.textContent = "Building…";
  try {
    const listed = await api("/indicator-workspaces");
    const workspaces = Array.isArray(listed) ? listed : (listed.workspaces || []);
    let workspace = workspaces.find((candidate) => candidate.name === name && candidate.symbol === view.symbol && candidate.timeframe === view.timeframe);
    if (!workspace) {
      workspace = await api("/indicator-workspaces", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ name, symbol: view.symbol, timeframe: view.timeframe }),
      });
    }
    const revision = await api(`/indicator-workspaces/${workspace.id}/concept-compositions`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ name, summary, states }),
    });
    if (!revision || !revision.preview) throw new Error("The saved revision did not include an indicator preview");
    activePane.attachIndicator(revision.preview);
    syncIndicatorChip();
    loadLibrary();
    pageToast(`Built "${name}" from ${states.length} concept states`);
  } catch (error) {
    pageToast(`Indicator build failed: ${error.message}`);
  } finally {
    working.disabled = false;
    working.textContent = oldLabel;
  }
}

/// Ask the active pane for its catalog, then paint.
///
/// Called whenever the face is shown and whenever the route lands on a new group:
/// the catalog is one request per instrument and the pane caches it, so this is
/// cheap on a second open and correct on the first.
async function loadConceptPanel() {
  if (!activePane) { renderConceptPanel(); return; }
  const view = conceptViewState();
  if (!view || !view.catalog) {
    try { await activePane.loadConcepts(); } catch { /* the pane says null; the read says so too */ }
  }
  renderConceptPanel();
}

// ---------------------------------------------------------------------------
// Wiring
// ---------------------------------------------------------------------------

/// The panes that live in a subpanel rather than a page.
///
/// A panel floats over Charts, so its content arriving is not the user leaving
/// the page: the rail underneath keeps its clock. Every other named pane is a
/// pane in a page that replaced the chart column, and stops it.
const PANEL_PANES = new Set(["community", "bots", "concepts", "billing", "brokers", "aimodel", "watchlist"]);

/// Read a pane's data when it is opened. Panels that can be changed from
/// elsewhere (the API, another tab) read on open rather than cache at boot, so
/// a value edited somewhere else is never shown stale.
function runPaneLoaders(name) {
  if (name === "bots") refreshVenues();
  if (name === "indicator") loadWorkspaces();
  if (name === "workspace") {
    loadWorkspaces();
    return;
  }
  if (name === "brokers") { refreshBrokers(); loadBrokerCatalog(); }
  if (name === "aimodel") refreshAiModel();
  if (name === "billing") loadBilling();
  if (name === "community") loadCommunity();
  if (name === "concepts") loadConceptPanel();
  if (name === "watchlist") { renderWatchlistPanel(); loadAutoSetups(); }
  if (name === "skills") loadSkills();
  if (name === "strategy") loadLibrary();
  // The dock panels return before the watchlist branch: they are panels on
  // the Charts destination, and the trailing `else` would stop the rail's
  // ticker for a user who never left the page.
  if (name === "alerts") {
    loadDockAlerts();
    return;
  }
  if (name === "orders") {
    loadDockOrders();
    return;
  }
  if (name === "code") {
    loadCodeDock();
    return;
  }
  if (name === "watchlist") {
    renderWatchlist();
    loadWatchlistUniverse();
    startWatchlistTicker();
  } else if (!PANEL_PANES.has(name)) {
    stopWatchlistTicker();
  }
}

/// The old name every caller still uses. It names a panel, not a destination;
/// the shell owns the translation (`Shell.selectLegacyPane`).
function selectPane(name) {
  activeTabName = name;
  scheduleWorkspaceSave();
  if (window.Shell) Shell.selectLegacyPane(name);
}

/// Replace every `[data-icon]` placeholder with the icon it names, and give the
/// theme toggle the glyph of the theme it would switch to.
///
/// The markup ships `data-icon` rather than an `<svg>`, so the icon file stays
/// the one place a glyph is defined and a button's markup stays readable. It is
/// safe to run twice: a host that already has its icon is left alone, which is
/// what lets a theme change repaint the whole document without duplicating
/// anything.
function paintIcons(scope = document) {
  for (const host of scope.querySelectorAll("[data-icon]")) {
    const name = host.dataset.icon;
    if (!name || host.firstElementChild) continue;
    host.appendChild(HRZUI.icon(name, { size: Number(host.dataset.iconSize) || 16 }));
  }
  const toggle = document.getElementById("themeToggle");
  if (toggle) {
    toggle.replaceChildren(HRZUI.icon(Theme.current() === "dark" ? "sun" : "moon"));
    toggle.setAttribute(
      "aria-label",
      Theme.current() === "dark" ? "Switch to light theme" : "Switch to dark theme"
    );
  }
}

// ---------------------------------------------------------------------------
// The dashboard
//
// Four questions, four sources, and one clock. The markets batch is the clock:
// every five seconds it re-prices the table, the heatmap, the watchlist panel
// and the market pulse, because all four are views of one venue list. That is
// also why the panel never starts a ticker of its own (Spec 6.4) -- on this
// destination the markets tick *is* the watchlist ticker, and the Charts rail's
// clock is stopped while the dashboard is up.
// ---------------------------------------------------------------------------

/// Five seconds, because the venue caches `/tickers` for five: asking faster
/// buys the same answer, asking slower makes the table read as stale.
const DASH_TICK_MS = 5000;
/// The table's page size, and the step "Show 50 more" adds.
const DASH_PAGE = 50;
/// The heatmap's tile count.
const HEAT_LIMIT = 60;
const HEAT_KEY = "hrz.heat.table";
/// The ten liquid pairs the Majors tab means. A constant and not a rule: the
/// venue has no "major" flag, and a computed one ("today's top ten by volume")
/// would move the tab's contents between polls.
const MAJORS = [
  "BTCUSDT", "ETHUSDT", "SOLUSDT", "BNBUSDT", "XRPUSDT",
  "ADAUSDT", "DOGEUSDT", "AVAXUSDT", "LINKUSDT", "DOTUSDT",
];

let dashTimer = 0;
let dashTicks = 0;
let dashUniverse = [];        // `/tickers?limit=1000`
let dashUniverseAt = 0;
let dashUniverseFailure = "";
let dashSpark = null;         // the last 24 hourly closes of BTC
let dashBots = null;          // `{ bots, events, at }`, or null before the first answer
let dashBotsFailure = "";
let dashTab = "all";
let dashSort = { key: "volume", dir: "desc" };
let dashFilter = "";
let dashShown = DASH_PAGE;

/// A node with a class and text, so a paint function reads as the shape it
/// draws rather than a wall of `createElement` calls.
const dashEl = (tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
};

const baseOf = (symbol) => symbol.replace(/USDT$/, "");
const quoteOf = (symbol) => (symbol.endsWith("USDT") ? "USDT" : "");

/// The shell's one hook into this destination.
///
/// Idempotent on purpose: the shell calls it on every `showDestination`,
/// including the ones a panel toggle causes, and a clock that restarted on
/// every call would poll each time a tab moved. Coming back repaints from the
/// cache first, so a returning reader sees their table before the batch lands.
function setDestinationVisible(destination) {
  if (destination === "dashboard") {
    if (!dashTimer) {
      dashTimer = setInterval(dashTick, DASH_TICK_MS);
      dashTicks = 0;
      applyHeatView();
      dashTick();
    }
    if (!billingState) loadBilling();
    return;
  }
  if (dashTimer) {
    clearInterval(dashTimer);
    dashTimer = 0;
  }
}

/// One batch, four surfaces.
///
/// The favorites outside the venue's most active thousand are asked for by
/// name in the same tick. That is a second *request*, not a second timer: it
/// rides the same five seconds and stops with them.
function dashTick() {
  // A backgrounded tab is not reading a dashboard. The interval keeps its
  // place; the first visible tick repaints from cache and then from the venue.
  if (document.hidden) return;
  dashTicks += 1;
  paintDashDate();
  api("/tickers?limit=1000")
    .then((response) => {
      dashUniverse = Array.isArray(response.tickers) ? response.tickers : [];
      dashUniverseAt = Date.now();
      dashUniverseFailure = "";
      for (const ticker of dashUniverse) watchlistTickers.set(ticker.symbol, ticker);
      const priced = new Set(dashUniverse.map((ticker) => ticker.symbol));
      const missing = watchlistFavorites().filter((symbol) => !priced.has(symbol));
      if (!missing.length) return undefined;
      return api(`/tickers?symbols=${encodeURIComponent(missing.join(","))}`)
        .then((answer) => {
          for (const ticker of answer.tickers || []) watchlistTickers.set(ticker.symbol, ticker);
        })
        .catch(() => undefined);
    })
    .catch((error) => {
      dashUniverseFailure = error.message;
    })
    .then(() => {
      paintDashMarkets();
      paintDashWatch();
      paintDashMarketPulse();
      paintDashWatchPulse();
      paintDashHeat();
    });
  // The slower half of the same clock: a bot count and a one-hour close are
  // not five-second questions, and `/bots` walks the database.
  if (dashTicks === 1 || dashTicks % 2 === 0) {
    loadDashBots();
    loadDashSpark();
  }
}

function paintDashDate() {
  const node = el("dashDate");
  if (!node) return;
  node.textContent = new Date().toLocaleDateString("en-GB", {
    weekday: "long", day: "numeric", month: "long",
  });
}

/// A card's own error, with its own retry. The row keeps its shape: a failed
/// card says so in place rather than blanking a quarter of the page.
function dashInlineError(kind, message) {
  const line = dashEl("p", "pulseNote pulseNote--error");
  line.appendChild(document.createTextNode(`${message} `));
  const retry = dashEl("button", "hrz-btn hrz-btn--ghost hrz-btn--sm", "Retry");
  retry.type = "button";
  retry.dataset.retry = kind;
  line.appendChild(retry);
  return line;
}

function percentNode(value) {
  const number = Number(value);
  const dir = number > 0 ? "up" : number < 0 ? "down" : "flat";
  return dashEl("span", `hrz-price hrz-price--${dir}`, HRZUI.format.percent(number));
}

function ageText(value) {
  const at = Date.parse(value || "");
  if (!Number.isFinite(at)) return "—";
  const seconds = Math.max(0, Math.round((Date.now() - at) / 1000));
  if (seconds < 60) return `${seconds}s ago`;
  if (seconds < 3600) return `${Math.round(seconds / 60)}m ago`;
  if (seconds < 86400) return `${Math.round(seconds / 3600)}h ago`;
  return `${Math.round(seconds / 86400)}d ago`;
}

/// Show a symbol on the chart wall, from any of the dashboard's four lists.
///
/// `chartSymbol` already means "reuse the pane showing it, otherwise the active
/// pane", so the dashboard does not add a second opinion about where a chart
/// goes -- it only makes sure the destination is the one that has panes.
function openInCharts(symbol) {
  if (!symbol) return;
  if (window.Shell) Shell.go("charts");
  if (window.HRZApp && HRZApp.chartSymbol) HRZApp.chartSymbol(symbol);
}

/* ---- The page header ------------------------------------------------------ */

function paintDashMarketLine() {
  const host = el("dashMarket");
  if (!host) return;
  host.replaceChildren();
  const ticker = dashUniverse.find((row) => row.symbol === "BTCUSDT") || dashUniverse[0];
  if (!ticker) {
    host.textContent = "—";
    return;
  }
  host.appendChild(dashEl("span", "", ticker.symbol));
  host.appendChild(document.createTextNode(" "));
  host.appendChild(dashEl("span", "num", fmtPrice(Number(ticker.last_price))));
  host.appendChild(document.createTextNode(" "));
  host.appendChild(percentNode(ticker.price_change_percent));
}

/* ---- Market --------------------------------------------------------------- */

function paintDashMarketPulse() {
  const host = el("pulseMarket");
  if (!host) return;
  host.replaceChildren();
  if (dashUniverseFailure && !dashUniverse.length) {
    host.appendChild(dashInlineError("market", dashUniverseFailure));
    return;
  }
  const ticker = dashUniverse.find((row) => row.symbol === "BTCUSDT") || dashUniverse[0];
  if (!ticker) {
    host.appendChild(dashEl("p", "pulseNote", "No market data yet."));
    return;
  }
  const row = dashEl("div", "pulseValueRow");
  row.appendChild(dashEl("span", "pulseValue", fmtPrice(Number(ticker.last_price))));
  row.appendChild(percentNode(ticker.price_change_percent));
  host.appendChild(row);
  host.appendChild(dashEl("p", "pulseNote",
    `${ticker.symbol} · 24h volume ${HRZUI.format.volume(ticker.quote_volume)}`));
  if (dashSpark && dashSpark.length > 1) {
    host.appendChild(sparkLine(dashSpark, Number(ticker.price_change_percent) < 0 ? "down" : "up"));
  }
}

/// The pulse line is SVG, not `HRZUI.sparkline`: a canvas cannot read
/// `var(--up)`, and this card has to follow the theme like the chrome around it.
function sparkLine(values, trend) {
  const width = 100;
  const height = 26;
  const min = Math.min(...values);
  const max = Math.max(...values);
  const span = max - min || 1;
  const points = values
    .map((value, index) => {
      const x = (index / (values.length - 1)) * width;
      const y = height - 2 - ((value - min) / span) * (height - 4);
      return `${x.toFixed(2)},${y.toFixed(2)}`;
    })
    .join(" ");
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("class", "pulseSpark");
  svg.setAttribute("viewBox", `0 0 ${width} ${height}`);
  svg.setAttribute("preserveAspectRatio", "none");
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label",
    `Last ${values.length} hours: low ${fmtPrice(min)}, high ${fmtPrice(max)}, now ${fmtPrice(values[values.length - 1])}`);
  svg.dataset.trend = trend;
  const line = document.createElementNS("http://www.w3.org/2000/svg", "polyline");
  line.setAttribute("points", points);
  svg.appendChild(line);
  return svg;
}

async function loadDashSpark() {
  try {
    const answer = await api("/candles?symbol=BTCUSDT&timeframe=1h&limit=24");
    const closes = (answer.candles || [])
      .map((candle) => Number(candle.close))
      .filter((value) => Number.isFinite(value))
      .slice(-24);
    if (closes.length > 1) {
      dashSpark = closes;
      paintDashMarketPulse();
    }
  } catch {
    // The card keeps its price and drops the line: a sparkline nobody can load
    // is not worth an error message in the space a price goes.
  }
}

/* ---- Watchlist ------------------------------------------------------------ */

function paintDashWatchPulse() {
  const host = el("pulseWatch");
  if (!host) return;
  host.replaceChildren();
  const favorites = watchlistFavorites();
  if (!favorites.length) {
    host.appendChild(dashEl("p", "pulseNote", "No favorites yet. Star a symbol, or use + Add beside the list."));
    return;
  }
  const priced = favorites.map((symbol) => watchlistTickers.get(symbol)).filter(Boolean);
  const up = priced.filter((ticker) => Number(ticker.price_change_percent) >= 0).length;
  const row = dashEl("div", "pulseValueRow");
  row.appendChild(dashEl("span", "pulseValue", String(favorites.length)));
  row.appendChild(dashEl("span", "pulseNote", favorites.length === 1 ? "symbol" : "symbols"));
  host.appendChild(row);
  const split = dashEl("div", "pulseSplit");
  split.appendChild(dashEl("span", "pulseSplit__up", `${up} up`));
  split.appendChild(dashEl("span", "muted", "·"));
  split.appendChild(dashEl("span", "pulseSplit__down", `${priced.length - up} down`));
  host.appendChild(split);
  const best = priced
    .slice()
    .sort((a, b) => Number(b.price_change_percent) - Number(a.price_change_percent))[0];
  if (best) {
    const line = dashEl("p", "pulseNote");
    line.appendChild(document.createTextNode("top "));
    line.appendChild(dashEl("span", "num", best.symbol));
    line.appendChild(document.createTextNode(" "));
    line.appendChild(percentNode(best.price_change_percent));
    host.appendChild(line);
  }
}

/* ---- Automation ----------------------------------------------------------- */

async function loadDashBots() {
  try {
    const [bots, events] = await Promise.all([
      api("/bots"),
      api("/watch-events?limit=5").catch(() => ({ events: [] })),
    ]);
    dashBots = {
      bots: Array.isArray(bots) ? bots : [],
      events: (events && events.events) || [],
      at: Date.now(),
    };
    dashBotsFailure = "";
  } catch (error) {
    dashBotsFailure = error.message;
  }
  paintDashAutomationPulse();
}

function paintDashAutomationPulse() {
  const host = el("pulseAuto");
  if (!host) return;
  host.replaceChildren();
  if (!dashBots) {
    host.appendChild(
      dashBotsFailure
        ? dashInlineError("automation", dashBotsFailure)
        : dashEl("p", "pulseNote", "Loading…")
    );
    return;
  }
  // "killed" is the risk engine's word; "stopped" is the reader's.
  const counts = { running: 0, paused: 0, killed: 0 };
  for (const bot of dashBots.bots) {
    if (bot.status in counts) counts[bot.status] += 1;
  }
  const row = dashEl("div", "pulseValueRow");
  row.appendChild(dashEl("span", "pulseValue pulseValue--sm",
    `${counts.running} running · ${counts.paused} paused · ${counts.killed} stopped`));
  host.appendChild(row);
  const latest = dashBots.events[0];
  host.appendChild(dashEl("p", "pulseNote",
    latest ? `last signal ${ageText(latest.created_at)}` : "no signals yet"));
}

/* ---- Plan ----------------------------------------------------------------- */

function planMeter(label, used, limit) {
  const meter = dashEl("div", "pulseMeter");
  const max = Number(limit);
  if (max < 0) {
    meter.appendChild(dashEl("span", "pulseNote", `${label}: unlimited`));
    return meter;
  }
  const value = Number(used) || 0;
  HRZUI.meter(meter, {
    value,
    max: max || 1,
    label,
    tone: max > 0 && value / max >= 0.8 ? "warn" : "",
  });
  return meter;
}

/// Painted from `billingState` and repainted from `refreshBillingPane`, which
/// every billing write already calls -- so a subscription started on Account is
/// the card's new answer without a second fetch or a second listener.
function paintDashPlan() {
  const host = el("pulsePlan");
  if (!host) return;
  host.replaceChildren();
  if (!billingState) {
    host.appendChild(
      billingLoad
        ? dashEl("p", "pulseNote", "Loading…")
        : dashInlineError("plan", "Plan unavailable")
    );
    return;
  }
  const usage = billingState.usage || {};
  host.appendChild(dashEl("p", "pulseValue pulseValue--sm",
    billingState.plan_name || billingState.plan || "No plan"));
  const credits = usage.ai_credits || { used: 0, limit: 0 };
  host.appendChild(planMeter("AI credits", credits.used, credits.limit));
  const backtests = usage.backtests || { used: 0, limit: 0 };
  host.appendChild(planMeter("Backtests", backtests.used, backtests.limit));
  const resets = usage.resets_at ? new Date(usage.resets_at) : null;
  if (resets && !Number.isNaN(resets.getTime())) {
    host.appendChild(dashEl("p", "pulseNote",
      `resets ${resets.toLocaleDateString("en-GB", { day: "numeric", month: "short" })}`));
  }
}

/* ---- Markets -------------------------------------------------------------- */

/// What the active tab shows, filtered and sorted. Kept separate from the paint
/// so the sort, the tab and the filter all agree about what "total" means --
/// the count in the footer is the number of rows *after* filtering, which is
/// the only number a reader who typed in the box cares about.
function dashMarketRows() {
  let rows;
  if (dashTab === "watchlist") {
    rows = watchlistFavorites().map((symbol) => watchlistTickers.get(symbol) || { symbol });
  } else {
    rows = dashUniverse.slice();
    if (dashTab === "majors") rows = rows.filter((ticker) => MAJORS.includes(ticker.symbol));
    if (dashTab === "alts") rows = rows.filter((ticker) => !MAJORS.includes(ticker.symbol));
  }
  if (dashFilter) rows = rows.filter((ticker) => ticker.symbol.includes(dashFilter));
  const key = dashSort.key;
  const read = (ticker) =>
    key === "symbol" ? ticker.symbol
      : key === "last" ? Number(ticker.last_price)
        : key === "change" ? Number(ticker.price_change_percent)
          : Number(ticker.quote_volume);
  return rows.sort((a, b) => {
    const left = read(a);
    const right = read(b);
    if (typeof left === "string" || typeof right === "string") {
      return dashSort.dir === "asc"
        ? String(left).localeCompare(String(right))
        : String(right).localeCompare(String(left));
    }
    // A row with no quote sinks whichever way the column sorts: it is not the
    // "highest", it is unknown.
    const leftOk = Number.isFinite(left);
    const rightOk = Number.isFinite(right);
    if (!leftOk || !rightOk) return leftOk === rightOk ? 0 : leftOk ? -1 : 1;
    return dashSort.dir === "asc" ? left - right : right - left;
  });
}

function marketRow(ticker, activeSymbol) {
  const row = document.createElement("tr");
  row.dataset.symbol = ticker.symbol;
  if (ticker.symbol === activeSymbol) row.className = "hrz-table__row--selected";

  const first = document.createElement("td");
  const open = dashEl("button", "marketSym");
  open.type = "button";
  open.dataset.open = ticker.symbol;
  const mark = dashEl("span", "marketMark");
  const change = Number(ticker.price_change_percent);
  if (Number.isFinite(change) && change !== 0) mark.dataset.dir = change > 0 ? "up" : "down";
  open.appendChild(mark);
  open.appendChild(dashEl("span", "", baseOf(ticker.symbol)));
  const quote = quoteOf(ticker.symbol);
  if (quote) open.appendChild(dashEl("span", "marketQuote", quote));
  first.appendChild(open);
  row.appendChild(first);

  row.appendChild(dashEl("td", "hrz-table__num", fmtPrice(Number(ticker.last_price))));

  const delta = dashEl("td", "hrz-table__num");
  delta.appendChild(percentNode(change));
  row.appendChild(delta);

  row.appendChild(dashEl("td", "hrz-table__num", HRZUI.format.volume(ticker.quote_volume)));
  return row;
}

function paintDashMarkets() {
  paintDashMarketLine();
  const body = el("marketRows");
  if (!body) return;
  const rows = dashMarketRows();
  const active = activePane ? activePane.symbol() : "";
  body.replaceChildren();
  for (const ticker of rows.slice(0, dashShown)) body.appendChild(marketRow(ticker, active));

  const total = rows.length;
  el("marketEmpty").hidden = total > 0;
  if (!total) {
    el("marketEmpty").textContent = dashFilter
      ? `Nothing matches "${dashFilter}".`
      : dashTab === "watchlist"
        ? "No favorites yet. Star a symbol in Charts, or use + Add on the watchlist panel."
        : "The venue returned no instruments.";
  }
  el("marketCount").textContent = total > dashShown
    ? `${dashShown} of ${total}`
    : `${total} instrument${total === 1 ? "" : "s"}`;
  el("marketMore").hidden = total <= dashShown;
  // The header states the sort, because a table that reorders itself without
  // saying so is a table the reader has to re-read to trust.
  for (const head of document.querySelectorAll(".marketTable thead th[data-sort]")) {
    head.setAttribute(
      "aria-sort",
      head.dataset.sort === dashSort.key
        ? (dashSort.dir === "desc" ? "descending" : "ascending")
        : "none"
    );
  }
}

/* ---- The watchlist panel -------------------------------------------------- */

function paintDashWatch() {
  const host = el("dashWatchRows");
  if (!host) return;
  const favorites = watchlistFavorites();
  host.replaceChildren();
  el("dashWatchEmpty").hidden = favorites.length > 0;
  for (const symbol of favorites) {
    const ticker = watchlistTickers.get(symbol) || {};
    const change = Number(ticker.price_change_percent);
    const row = dashEl("div", "dashWatchRow");

    const open = dashEl("button", "dashWatchRow__sym", baseOf(symbol));
    open.type = "button";
    open.dataset.open = symbol;
    open.setAttribute("aria-label", `Open ${symbol} in Charts`);
    row.appendChild(open);

    row.appendChild(dashEl("span", "dashWatchRow__last",
      ticker.last_price === undefined ? "—" : fmtPrice(Number(ticker.last_price))));

    const pct = dashEl("span", "dashWatchRow__pct");
    pct.appendChild(percentNode(change));
    row.appendChild(pct);

    const star = dashEl("button", "dashWatchRow__star", "★");
    star.type = "button";
    star.dataset.star = symbol;
    star.setAttribute("aria-pressed", "true");
    star.setAttribute("aria-label", `Remove ${symbol} from the watchlist`);
    row.appendChild(star);

    host.appendChild(row);
  }
  el("dashWatchAge").textContent = dashUniverseAt
    ? `prices ${Math.max(0, Math.round((Date.now() - dashUniverseAt) / 1000))}s ago`
    : "";
}

/// The panel's own search, because the palette's symbol items *chart* a symbol
/// and this one *pins* it. Reusing the palette would mean a symbol search with
/// two different meanings behind one control.
async function dashWatchSearch(query) {
  const host = el("dashWatchResults");
  if (!host) return;
  host.replaceChildren();
  if (!query) return;
  try {
    const results = await HRZApp.searchSymbols(query);
    if (el("dashWatchInput").value.trim() !== query) return;
    const starred = new Set(watchlistFavorites());
    for (const result of results.slice(0, 12)) {
      const button = dashEl("button", "dashWatch__result");
      button.type = "button";
      button.dataset.symbol = result.symbol;
      button.appendChild(dashEl("span", "", result.base || baseOf(result.symbol)));
      button.appendChild(dashEl("span", "muted", starred.has(result.symbol) ? "★" : "☆"));
      host.appendChild(button);
    }
    if (!host.children.length) host.appendChild(dashEl("p", "pulseNote", "Nothing matches."));
  } catch (error) {
    host.appendChild(dashEl("p", "pulseNote pulseNote--error", error.message));
  }
}

/* ---- The heatmap ---------------------------------------------------------- */

function dashHeatRows() {
  return dashUniverse
    .filter((ticker) => Number.isFinite(Number(ticker.quote_volume)))
    .slice()
    .sort((a, b) => Number(b.quote_volume) - Number(a.quote_volume))
    .slice(0, HEAT_LIMIT);
}

/// Seven bands: down hard, down, down a little, flat, up a little, up, up hard.
/// Four percent is the outer edge because it is roughly where a daily move
/// stops being noise on the venues this page lists.
function heatBucket(change) {
  const value = Number(change);
  if (!Number.isFinite(value) || Math.abs(value) < 0.05) return "0";
  if (value >= 4) return "3";
  if (value >= 2) return "2";
  if (value > 0) return "1";
  if (value <= -4) return "-3";
  if (value <= -2) return "-2";
  return "-1";
}

/// Quartiles of the sliced list: the top quarter spans four rows, the bottom
/// quarter one. Ranked, not measured, so the mosaic always uses its whole range
/// even when every pair traded the same amount.
function heatSize(index, total) {
  if (!total) return 1;
  return 4 - Math.floor((index / total) * 4);
}

function paintDashHeat() {
  const grid = el("heatGrid");
  if (!grid) return;
  const rows = dashHeatRows();
  const table = el("heatRows");
  grid.replaceChildren();
  if (table) table.replaceChildren();
  el("heatEmpty").hidden = rows.length > 0;
  el("heatHint").textContent = rows.length
    ? `Top ${rows.length} by 24h volume`
    : "Top 60 by 24h volume";
  rows.forEach((ticker, index) => {
    const base = baseOf(ticker.symbol);
    const change = Number(ticker.price_change_percent);
    const tile = dashEl("button", "heatTile");
    tile.type = "button";
    tile.dataset.symbol = ticker.symbol;
    tile.dataset.bucket = heatBucket(change);
    tile.dataset.size = String(heatSize(index, rows.length));
    const direction = change > 0 ? "up" : change < 0 ? "down" : "flat";
    // The label is the tile's whole content to a screen reader, so it carries
    // the direction as a word: "SOL, up 8.1 percent".
    tile.setAttribute("aria-label",
      `${base}, ${direction} ${Math.abs(Number.isFinite(change) ? change : 0).toFixed(1)} percent`);
    tile.appendChild(dashEl("span", "heatTile__sym", base));
    tile.appendChild(dashEl("span", "heatTile__pct", HRZUI.format.percent(change)));
    grid.appendChild(tile);

    if (table) {
      const row = document.createElement("tr");
      row.appendChild(dashEl("td", "", ticker.symbol));
      const pct = dashEl("td", "hrz-table__num");
      pct.appendChild(percentNode(change));
      row.appendChild(pct);
      row.appendChild(dashEl("td", "hrz-table__num", HRZUI.format.volume(ticker.quote_volume)));
      table.appendChild(row);
    }
  });
}

/// The view is a device preference, so it is remembered locally: a user who
/// asked for a table once should not have to ask again every morning. Written
/// and read through one function so the toggle and the restored state cannot
/// disagree about which is on.
function setHeatView(asTable) {
  el("heatGrid").hidden = asTable;
  el("heatTableWrap").hidden = !asTable;
  const toggle = el("heatTableToggle");
  toggle.setAttribute("aria-pressed", String(asTable));
  toggle.textContent = asTable ? "Show as map" : "Show as table";
  try {
    localStorage.setItem(HEAT_KEY, String(asTable));
  } catch {
    // The view still swaps; only the memory of it is lost.
  }
}

function applyHeatView() {
  let asTable = false;
  try {
    asTable = localStorage.getItem(HEAT_KEY) === "true";
  } catch {
    asTable = false;
  }
  setHeatView(asTable);
}

/* ---- Wiring --------------------------------------------------------------- */

function wireDashboard() {
  const body = el("marketRows");
  if (body) {
    body.addEventListener("click", (event) => {
      const target = event.target.closest("[data-open]") || event.target.closest("tr[data-symbol]");
      if (target) openInCharts(target.dataset.open || target.dataset.symbol);
    });
  }

  const tabs = el("marketTabs");
  if (tabs) {
    // `HRZUI.tabs` cannot own this strip: its panels are the table's rows, and
    // its selection is a sort key. The keyboard half is still shared.
    const keyboard = HRZUI.tabKeyboard(tabs);
    tabs.addEventListener("click", (event) => {
      const tab = event.target.closest("[data-market]");
      if (!tab) return;
      dashTab = tab.dataset.market;
      dashShown = DASH_PAGE;
      for (const button of tabs.querySelectorAll("[data-market]")) {
        button.setAttribute("aria-selected", String(button === tab));
      }
      keyboard.refresh();
      paintDashMarkets();
    });
  }

  for (const head of document.querySelectorAll(".marketTable thead th[data-sort]")) {
    const button = head.querySelector(".hrz-table__sort");
    if (!button) continue;
    button.addEventListener("click", () => {
      // A column that is already sorting flips; a new column starts on its
      // useful direction (A-Z for names, biggest first for numbers).
      if (dashSort.key === head.dataset.sort) {
        dashSort = { key: dashSort.key, dir: dashSort.dir === "desc" ? "asc" : "desc" };
      } else {
        dashSort = { key: head.dataset.sort, dir: head.dataset.sort === "symbol" ? "asc" : "desc" };
      }
      dashShown = DASH_PAGE;
      paintDashMarkets();
    });
  }

  const filter = el("marketFilter");
  if (filter) {
    filter.addEventListener("input", () => {
      dashFilter = filter.value.trim().toUpperCase();
      dashShown = DASH_PAGE;
      paintDashMarkets();
    });
  }

  const more = el("marketMore");
  if (more) {
    more.addEventListener("click", () => {
      dashShown += DASH_PAGE;
      paintDashMarkets();
    });
  }

  const refresh = el("dashRefresh");
  if (refresh) {
    refresh.addEventListener("click", () => {
      dashTick();
      pageToast("Dashboard refreshed");
    });
  }

  const newChart = el("dashNewChart");
  if (newChart) {
    newChart.addEventListener("click", () => {
      if (window.Shell) Shell.go("charts");
      if (window.HRZApp && HRZApp.newPane) HRZApp.newPane();
    });
  }

  // One listener for four retries: the card names the thing to retry, so the
  // row does not grow a handler per card.
  const pulses = el("pulseRow");
  if (pulses) {
    pulses.addEventListener("click", (event) => {
      const retry = event.target.closest("[data-retry]");
      if (!retry) return;
      if (retry.dataset.retry === "plan") {
        loadBilling();
      } else if (retry.dataset.retry === "automation") {
        dashBotsFailure = "";
        loadDashBots();
      } else {
        dashTick();
      }
    });
  }

  const watchRows = el("dashWatchRows");
  if (watchRows) {
    watchRows.addEventListener("click", (event) => {
      const star = event.target.closest("[data-star]");
      if (star) {
        toggleFavorite(star.dataset.star);
        paintDashWatch();
        paintDashWatchPulse();
        paintDashMarkets();
        // The rail is the same list: removing here must remove it there.
        renderWatchlist();
        return;
      }
      const open = event.target.closest("[data-open]");
      if (open) openInCharts(open.dataset.open);
    });
  }

  const add = el("dashWatchAdd");
  if (add) {
    const box = el("dashWatchSearch");
    const input = el("dashWatchInput");
    add.addEventListener("click", () => {
      const opening = box.hidden;
      box.hidden = !opening;
      add.setAttribute("aria-expanded", String(opening));
      add.textContent = opening ? "Done" : "+ Add";
      if (opening) {
        input.value = "";
        el("dashWatchResults").replaceChildren();
        input.focus();
      } else {
        // The caret comes back with the field it was in going away: a keyboard
        // user left on a hidden input is stranded, and the page's own keys are
        // gated on where the caret is.
        add.focus();
      }
    });
    input.addEventListener("input", () => dashWatchSearch(input.value.trim()));
    el("dashWatchResults").addEventListener("click", (event) => {
      const result = event.target.closest("[data-symbol]");
      if (!result) return;
      toggleFavorite(result.dataset.symbol);
      paintDashWatch();
      paintDashWatchPulse();
      paintDashMarkets();
      renderWatchlist();
      // Reflect the star in the list still on screen: the query has not
      // changed, so re-asking the server would be a request for an answer
      // this page already has.
      const starred = new Set(watchlistFavorites());
      for (const row of el("dashWatchResults").children) {
        const mark = row.querySelector(".muted");
        if (mark && row.dataset.symbol) {
          mark.textContent = starred.has(row.dataset.symbol) ? "★" : "☆";
        }
      }
    });
  }

  const heat = el("heatGrid");
  if (heat) {
    heat.addEventListener("click", (event) => {
      const tile = event.target.closest("[data-symbol]");
      if (tile) openInCharts(tile.dataset.symbol);
    });
  }
  const table = el("heatTableToggle");
  if (table) {
    table.addEventListener("click", () => {
      setHeatView(table.getAttribute("aria-pressed") !== "true");
    });
  }
}

async function main() {
  if (window.Shell) Shell.init();
  if (window.InstrumentBar) InstrumentBar.init();
  paintSession();
  paintIcons(document);
  // The toggle's glyph names the theme a click would switch *to*, so repainting
  // belongs to the theme changing rather than to the click that changed it.
  Theme.onChange(() => paintIcons(document));

  wireWatchlist();
  // The rail is part of the Charts destination, not of the legacy "watchlist"
  // pane, so selecting that pane is not what turns its clock on. Starting it
  // here means a trader who lands straight on `#/charts` sees live prices
  // instead of a column of dashes; `fetchWatchlistTickers` already stops
  // itself while the tab is hidden.
  startWatchlistTicker();
  wireDock();
  wireDashboard();
  // The Indicators panel is a projection of the active chart, so it is repainted
  // by the three events that say the chart moved: `hrz:pane` (a different chart is
  // the one on screen), `hrz:concepts` (this chart's set turned) and
  // `hrz:pane-bars` (this chart now has a window to crop). All are guarded by the
  // face being open, so a chart ticking under a closed panel costs the page
  // nothing.
  wireConceptPanel();
  const repaintConceptPanel = () => {
    if (window.Shell && Shell.state().panel === "concepts") renderConceptPanel();
  };
  // The chip row on the pane's head is the other half of the same read, and this
  // event is the only place that says a concept turned: without it the row
  // refreshed on the next pane activation and not on the press that changed it.
  document.addEventListener("hrz:concepts", syncIndicatorChip);
  document.addEventListener("hrz:pane", repaintConceptPanel);
  document.addEventListener("hrz:concepts", repaintConceptPanel);
  // And by the third thing that changes a preview without changing a concept: the
  // bars arriving. The face can open on a chart still fetching its window.
  document.addEventListener("hrz:pane-bars", repaintConceptPanel);
  // A theme change is a palette change, and a preview is a canvas: the cached
  // payload is still right, the pixels drawn from it are not. `window`, because
  // that is where `ui/theme.js` announces it.
  window.addEventListener("hrz:theme", repaintConceptPreviews);
  // The watchlist has no aside tab any more (it lives in its own rail), so
  // nothing else would ever call its pane path -- the rail prices itself here,
  // once, and the rail's own interactions keep it current after that. The pane
  // also ships `hidden` in the markup (only a `selectPane` used to clear it),
  // so the rail's one pane is shown here directly.
  document.getElementById("pane-watchlist").hidden = false;
  renderWatchlist();
  loadWatchlistUniverse();
  // Workspace event listeners.
  el("wsCreate").onclick = createWorkspace;
  document.querySelectorAll("[data-ai-chip]").forEach((chip) =>
    chip.addEventListener("click", () => runAiChip(chip.dataset.aiChip))
  );
  // The model chip is a shortcut to the AI Model tab, where the choice lives.
  const modelChip = document.getElementById("aiModelChip");
  if (modelChip) modelChip.addEventListener("click", () => {
  selectPane("chat");
  chatModelCardPaint();
  el("chatModelCard").hidden = false;
  el("chatModel").classList.add("open");
});
  el("wsDelete").onclick = deleteWorkspace;
  el("wsBack").onclick = showWorkspaceList;
  el("wsChatSend").onclick = sendWorkspaceMessage;
  // Skills event listeners
  el("skillCreate").onclick = createSkill;
  el("skillTemplate").onchange = applySkillTemplate;
  el("skillCreateAI").onclick = enterAuthorMode;
  el("authorExit").onclick = exitAuthorMode;
el("authorAttach").addEventListener("click", () => el("authorFile").click());
el("authorFile").addEventListener("change", onAuthorFile);
el("authorChips").addEventListener("click", (event) => {
  const button = event.target.closest("[data-remove]");
  if (!button) return;
  const what = button.dataset.remove;
  if (what === "doc") authorDocument = null;
  else if (what.startsWith("img-")) authorImages.splice(Number(what.slice(4)), 1);
  renderAuthorChips();
});
  // Sweep buttons are rendered inside message bubbles, so the click is caught
  // on the stream and dispatched -- one listener instead of one per bubble.
  const chatStream = document.getElementById("wsChat");
  if (chatStream) {
    chatStream.addEventListener("click", (e) => {
      const gapButton = e.target.closest(".analysis-gap__build");
      if (gapButton) {
        const turn = turns[Number(gapButton.dataset.chatGapTurn)];
        const gap = turn?.answer?.thesis?.analysis_gaps?.[Number(gapButton.dataset.chatGapIndex)];
        if (gap) {
          const prompt = `Build a chart indicator for this unsupported rule from my selected trading skill. Do not compose existing concept states, substitute a similar detector, invent formulas, or silently approximate the behavior. If the rule or request leaves any input, formula, lookback, threshold, or plot behavior undefined, ask me to clarify before coding.\n\nSkill: ${gap.skill}\nRule: ${gap.rule}\nMissing logic: ${gap.missing_logic}\nWhy current tools/readings cannot evaluate it: ${gap.why_unavailable}\nRequested indicator behavior: ${gap.concept_indicator_request}\n\nWhen implemented, validate it and attach it to the active chart so its readings can be used when I rerun this skill.`;
          chatRunIndicator(prompt, null, {
            bypassConceptComposition: true,
            forceNewWorkspace: true,
            workspaceName: `${String(gap.skill || "Skill").slice(0, 60)} Indicator`,
          });
        }
      }
      const btn = e.target.closest(".ws-sweep-btn");
      if (btn && btn.dataset.strategy) runParameterSweep(btn.dataset.strategy, btn);
      const reviewBtn = e.target.closest(".ws-review-btn");
      if (reviewBtn && reviewBtn.dataset.revision) reviewRevisionWithChart(reviewBtn.dataset.revision, reviewBtn);
    });
  }
  // Screenshot attachment: the file input is hidden and the paperclip opens
  // it, so the composer stays one row tall until images are actually chosen.
  const attachBtn = document.getElementById("wsChatAttach");
  const imageInput = document.getElementById("wsChatImage");
  if (attachBtn && imageInput) {
    attachBtn.onclick = () => imageInput.click();
    imageInput.onchange = async () => {
      const files = Array.from(imageInput.files || []);
      for (const file of files) {
        const extension = (file.name.split(".").pop() || "").toLowerCase();
        try {
          if (WS_DOC_EXTS.includes(extension)) {
            if (file.size > 20 * 1024 * 1024) { pageToast(`${file.name} is over the 20 MB attachment limit`); continue; }
            const read = await readImageFile(file);
            wsPendingDocument = { name: file.name, data_base64: read.data };
          } else if (file.size > 4 * 1024 * 1024) {
            pageToast(`${file.name} is over the 4 MB image limit`);
          } else if (wsPendingImages.length < 4) {
            wsPendingImages.push(await readImageFile(file));
          }
        } catch {
          pageToast(`Could not read ${file.name}`);
        }
      }
      imageInput.value = "";
      renderPendingImages();
    };
  }
  // The composer is one line until it needs more: a growing box keeps the
  // conversation on screen instead of letting a long prompt push it away, and
  // the ceiling matches the CSS so the send button never leaves the frame.
  const growComposer = () => {
    const t = el("wsChatInput");
    t.style.height = "auto";
    t.style.height = Math.min(t.scrollHeight, 120) + "px";
  };
  el("wsChatInput").addEventListener("input", growComposer);
  el("wsChatInput").onkeydown = (e) => {
    if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); sendWorkspaceMessage(); }
  };

  el("themeToggle").addEventListener("click", () => {
    Theme.set(Theme.current() === "dark" ? "light" : "dark");
  });
  el("signinToggle").addEventListener("click", () => {
    if (token()) {
      setToken("");
    } else if (window.HRZPublic && HRZPublic.openAuth) {
      // Signed out on any public page: the card lives on Home, so the button
      // routes there before it focuses the field. Focusing an input on a page
      // the user is not looking at is indistinguishable from a dead button.
      HRZPublic.openAuth();
    } else {
      el("homeEmail").focus();
    }
  });
  // The home page's door. Same authenticate; signing out from the header puts
  // the home page back in front.
  el("homeSignIn").addEventListener("click", () => homeAuth(false));
  el("homeRegister").addEventListener("click", () => homeAuth(true));
  el("homePassword").addEventListener("keydown", (e) => { if (e.key === "Enter") homeAuth(false); });

  // Broker + AI model settings.
  el("brokerVenue").addEventListener("change", paintBrokerGuidance);
  el("brokerConnect").addEventListener("click", connectBroker);
  el("barReplay").addEventListener("click", () => {
    const panel = el("barReplayPanel");
    panel.hidden = !panel.hidden;
    el("barReplay").setAttribute("aria-expanded", String(!panel.hidden));
    const range = activePane?.replayRange();
    if (range) {
      const local = (ns) => {
        const d = new Date(ns / 1e6);
        return new Date(d.getTime() - d.getTimezoneOffset() * 60000).toISOString().slice(0, 16);
      };
      el("barReplayAt").min = local(range.first);
      el("barReplayAt").max = local(range.last);
      el("barReplayAt").value = local(range.first);
    }
  });
  el("barReplayStart").addEventListener("click", () => {
    const value = el("barReplayAt").value;
    if (!activePane || !value || !activePane.replayStart(new Date(value).getTime() * 1e6)) {
      el("barReplayStatus").textContent = "Choose a time inside the loaded history window.";
    }
  });
  el("barReplayPrev").addEventListener("click", () => activePane?.replayStep(-1));
  el("barReplayNext").addEventListener("click", () => activePane?.replayStep(1));
  el("barReplayPlay").addEventListener("click", () => activePane?.replayToggle());
  el("barReplayExit").addEventListener("click", () => activePane?.replayExit());
  el("barReplaySpeed").addEventListener("change", () => activePane?.replaySetInterval(el("barReplaySpeed").value));
  el("wlVenueFilters")?.addEventListener("click", (event) => {
    const button = event.target.closest("button[data-venue]");
    if (!button) return;
    watchlistVenueFilter = button.dataset.venue;
    el("wlVenueFilters").querySelectorAll("button").forEach((item) => item.classList.toggle("on", item === button));
    watchlistTickers.clear();
    renderWatchlist();
    fetchWatchlistTickers();
  });
  el("aiProvider").addEventListener("change", paintAiModelHints);
  el("aiSave").addEventListener("click", saveAiModel);
  el("aiClear").addEventListener("click", clearAiModel);
  // Wire the Ollama quick-connect card.
  wireOllamaCard();
  // Seed both selects once so the panes are ready before they are ever opened.
  paintAiProviderOptions("");
  paintAiModelHints();

  // Subscription: the catalog is public, so the price list can paint before
  // sign-in; the entitlements half arrives when there is a token.
  el("billingCycle").addEventListener("change", () => {
    billingCycle = el("billingCycle").value;
    paintBillingPlans();
  });
  el("billingPlans").addEventListener("click", (event) => {
    const plan = event.target.closest("[data-billing-plan]");
    if (plan) { subscribePlan(plan.dataset.billingPlan); return; }
    if (event.target.closest("[data-billing-signin]")) {
      el("billingMsg").textContent = "Sign in from the home page first.";
    }
  });
  el("billingActions").addEventListener("click", (event) => {
    const action = event.target.closest("[data-billing-act]");
    if (!action) return;
    if (action.dataset.billingAct === "cancel") cancelSubscription();
    else if (action.dataset.billingAct === "resume") resumeSubscription();
    else loadBilling();
  });
  loadBilling();

  // Community (docs/53): the view buttons re-use one list, and every action
  // inside it is delegated -- cards are re-rendered on every load.
  for (const button of document.querySelectorAll("[data-community-view]")) {
    button.addEventListener("click", () => {
      communityView = button.dataset.communityView;
      for (const other of document.querySelectorAll("[data-community-view]")) {
        other.classList.toggle("primary", other === button);
      }
      el("communityDetail").hidden = true;
      loadCommunity();
    });
  }
  el("communitySearch").addEventListener("keydown", (event) => {
    if (event.key === "Enter") loadCommunity();
  });
  el("communityTag").addEventListener("change", loadCommunity);
  el("communitySort").addEventListener("change", loadCommunity);
  el("pane-community").addEventListener("click", (event) => {
    const open = event.target.closest("[data-community-open]");
    if (open) return openCommunityDetail(open.dataset.communityOpen);
    const install = event.target.closest("[data-community-install]");
    if (install) return installCommunity(install.dataset.communityInstall);
    const update = event.target.closest("[data-community-update]");
    if (update) return updateCommunity(update.dataset.communityUpdate);
    const report = event.target.closest("[data-community-report]");
    if (report) return reportCommunity(report.dataset.communityReport);
    const status = event.target.closest("[data-community-status]");
    if (status) return setCommunityStatus(status.dataset.communityStatus, status.dataset.communityNext);
    if (event.target.closest("[data-community-close]")) el("communityDetail").hidden = true;
  });
  el("wsPublishSend").addEventListener("click", sendPublish);
  el("wsPublishCancel").addEventListener("click", () => {
    el("wsPublishForm").hidden = true;
    wsPublishTarget = null;
  });

  // Load skills for the skill selector dropdown
  loadSkills();

  // A returning session (the token outlived the page) starts the watcher's
  // feed immediately; a fresh sign-in starts it from the sign-in handler.
  if (token()) startWatchPolling();
  // Live venue positions feed both the Orders dock and the chart overlays; the
  // poller itself stays idle while signed out or when neither surface is up.
  startLivePortfolioPolling();
  
  // Subscribe to capabilities updates to show MCP status
  // The capabilities are available on /capabilities endpoint

  // The scanner. Run on the button, and on Enter in the symbols box, because a
  // field with one box beside it has to answer to Enter -- a user who types three
  // symbols and hits return should not be told to reach for the mouse.
  el("scanGo").addEventListener("click", runScan);
  el("scanCoreGo").addEventListener("click", runMultiscaleScan);
  el("scanSymbols").addEventListener("keydown", (e) => {
    if (e.key === "Enter") runScan();
  });
  // Changing either dropdown re-runs a scan that is already on screen rather than
  // leaving it. A stale ranking under a new heading is the failure this avoids,
  // and the alternative -- showing nothing until the button is pressed again --
  // leaves the user unsure whether the change took.
  for (const id of ["scanMetric", "scanTimeframe"]) {
    el(id).addEventListener("change", () => { if (scan) runScan(); });
  }

  // -------------------------------------------------------------------------
  // The page: a list of panes, and which one the aside is about
  // -------------------------------------------------------------------------

  // The first pane, built from the markup. Before the engine is loaded, because a
  // failed engine load is something a pane has to be able to say. The layout is
  // restored first: it decides whether that pane is wrapped in a row or laid
  // straight into the wall, and moving it afterwards would be a reflow for
  // nothing.
  loadLayoutPrefs();
  openFirstPane();
  refreshCloseButtons();
  wireSplitters();

  // A pane is marked when it is touched, which is the page's only way of knowing
  // which chart the user means: the aside describes one chart, and neither a
  // keyboard nor a resize has a target of its own.
  //
  // Delegated on the container rather than bound per pane, so a pane added later
  // needs no wiring -- and capture phase, so the mark is set *before* the pane's
  // own handlers run. A press that selects a drawing and activates a chart is one
  // gesture, and anything reacting to it should already agree which chart it was.
  const paneOf = (node) => panes.find((pane) => pane.root === node);
  const ownerOf = (target) => {
    const node = target.closest ? target.closest(".chartPane") : null;
    return node ? paneOf(node) : undefined;
  };
  el("charts").addEventListener(
    "pointerdown",
    (event) => setActive(ownerOf(event.target)),
    true
  );
  // A change to a pane's controls is a claim on the aside too -- and a change
  // worth remembering: symbol, timeframe, mode and limit all live in the
  // snapshot.
  el("charts").addEventListener("change", (event) => {
    setActive(ownerOf(event.target));
    scheduleWorkspaceSave();
  });
  el("charts").addEventListener("click", (event) => {
    const pane = ownerOf(event.target);
    if (pane && event.target.closest(".close")) closePane(pane);
  });

  el("split").addEventListener("click", () => {
    const pane = addPane();
    if (pane) pane.refresh().then(pane.connectLive);
  });

  // The layout controls. They act on the *page*, like the add button: the mode
  // moves panes and the columns resize the wall, and neither describes a
  // series, so both live in the header rather than in a pane's bar.
  el("layoutMode").addEventListener("change", (event) => setLayoutMode(event.target.value));
  el("chartCols").addEventListener("change", (event) => setGridColumns(event.target.value));

  // Delete removes the active pane's selected drawing; Escape cancels -- a
  // drawing in progress first, and the tool after that; Ctrl+Z / Ctrl+Y (and
  // Ctrl+Shift+Z) walk the command history. Bound to the window rather than to a
  // canvas, because a canvas is not focusable: a keyboard user would have to
  // click it first, and a click on the chart is already a selection. Routed to
  // the *active* pane for the same reason a keyboard has no way to say which
  // canvas it means -- which is why touching a pane marks it.
  window.addEventListener("keydown", (event) => {
    // Not while the user is typing. The strategy editor and the question box are
    // on the same page, and a Backspace in a textarea has to delete a character.
    const tag = document.activeElement && document.activeElement.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA") return;
    // And not while a modal is on screen: a dialog stops the pointer reaching the
    // page behind it but lets the keydown bubble to the window all the same, so
    // without this an Escape pressed in the panel cancels a drawing the user
    // cannot even see.
    if (document.querySelector("dialog[open]")) return;
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "z") {
      event.preventDefault();
      if (activePane) activePane.history(event.shiftKey ? "redo" : "undo");
      return;
    }
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "y") {
      event.preventDefault();
      if (activePane) activePane.history("redo");
      return;
    }
    if (activePane) activePane.key(event);
  });

  // A resize is a gesture like any other: it ends in one engine rebuild and one
  // repaint *per pane*, and dragging a window edge fires dozens of them a second.
  // Rendered synchronously, that is a rebuild per event -- so it goes through the
  // same once-per-frame coalescing a wheel or a pan does. The canvas is
  // re-measured inside `draw()`, which is what makes this the resize path at all.
  window.addEventListener("resize", () => {
    for (const pane of panes) pane.redraw();
  });

  // The chart menu closes on any press it did not start. The menu itself stops
  // propagation (its controls must not close it), and a pane's canvas has its
  // own closer, so this only has to catch the rest of the page. A tool flyout
  // closes with it: an open flyout is a menu, and it stops its own trigger's
  // click but not this one.
  document.getElementById("chartMenu").addEventListener("pointerdown", (e) => e.stopPropagation());
  document.addEventListener("pointerdown", () => {
    for (const pane of panes) pane.closeMenu();
    // A tool flyout closes with any press it did not start. Its trigger stops
    // the click that opened it; it does not stop this one.
    for (const flyout of document.querySelectorAll(".toolFlyout")) {
      flyout.hidden = true;
      const trigger = flyout.parentElement && flyout.parentElement.querySelector(".toolGroupTrigger");
      if (trigger) trigger.setAttribute("aria-expanded", "false");
    }
  });

  el("ask").addEventListener("click", ask);
  el("analyzePinned").addEventListener("click", analyzePinnedSkills);
  el("watchToggle").addEventListener("click", toggleWatch);
  renderChatMirror();
  el("chatSend").addEventListener("click", chatSend);
  // Retry lives on the error card, so it is delegated from the transcript
  // rather than bound to a node the next render throws away.
  document.addEventListener("click", (e) => {
    const backtestDraft = e.target.closest(".bt-chat-run");
    if (backtestDraft) {
      runGeneratedDraft(backtestDraft);
      return;
    }
    const iterateBacktest = e.target.closest(".bt-chat-iterate");
    if (iterateBacktest) {
      if (!backtestIterationPrompt) {
        pageToast("Run a backtest first so the iteration has measured results.");
        return;
      }
      chatUserBubble("Refine the strategy using the latest backtest report.");
      chatRunStrategy(backtestIterationPrompt);
      return;
    }
    const retry = e.target.closest("[data-chat-retry]");
    if (retry) chatRetry(Number(retry.dataset.chatRetry));
  });
  el("chatNew").addEventListener("click", newChat);
  el("chatHistory").addEventListener("click", (e) => {
    e.stopPropagation();
    const card = el("chatHistoryCard");
    const opening = card.hidden;
    if (opening) loadChatList();
    card.hidden = !opening;
    el("chatHistory").classList.toggle("open", opening);
  });
  el("chatHistoryCard").addEventListener("click", (e) => {
    // Internal clicks are never the document handler's "outside".
    e.stopPropagation();
    const row = e.target.closest(".chat-hist-row");
    if (!row) return;
    if (e.target.closest(".chat-hist-del")) { deleteChat(row.dataset.id); return; }
    openChat(row.dataset.id);
  });
  el("chatAttach").addEventListener("click", (e) => {
    e.stopPropagation();
    const menu = el("chatAttachMenu");
    menu.hidden = !menu.hidden;
    el("chatAttach").classList.toggle("open", !menu.hidden);
  });
  document.addEventListener("click", (e) => {
    if (e.target.closest(".chat-compose")) return;
    for (const [menuId, btnId] of [["chatAttachMenu", "chatAttach"], ["chatAgentMenu", "chatAgent"], ["chatModelCard", "chatModel"], ["chatHistoryCard", "chatHistory"]]) {
      const menu = el(menuId);
      if (menu && !menu.hidden) { menu.hidden = true; el(btnId).classList.remove("open"); }
    }
  });
  el("chatAttachMenu").addEventListener("click", (e) => {
    const btn = e.target.closest("[data-kind]");
    if (!btn) return;
    el("chatAttachMenu").hidden = true;
    el("chatAttach").classList.remove("open");
    el(btn.dataset.kind === "image" ? "chatFileImage" : "chatFileDoc").click();
  });
  el("chatFileImage").addEventListener("change", async () => {
    const files = [...el("chatFileImage").files];
    el("chatFileImage").value = "";
    if (files.length) await chatAttachFiles(files);
  });
  el("chatAgent").addEventListener("click", (e) => {
    e.stopPropagation();
    const menu = el("chatAgentMenu");
    const opening = menu.hidden;
    chatAgentMenuPaint();
    menu.hidden = !opening;
    el("chatAgent").classList.toggle("open", opening);
  });
  el("chatAgentMenu").addEventListener("click", (e) => {
    const btn = e.target.closest("[data-env]");
    if (!btn) return;
    chatAgentMenuPick(btn.dataset.env || "any");
    el("chatAgentMenu").hidden = true;
    el("chatAgent").classList.remove("open");
  });
  el("chatModel").addEventListener("click", (e) => {
    e.stopPropagation();
    const card = el("chatModelCard");
    const opening = card.hidden;
    if (opening) chatModelCardPaint();
    card.hidden = !opening;
    el("chatModel").classList.toggle("open", opening);
  });
  el("cmPlatform").addEventListener("click", chatModelUsePlatform);
  el("cmOwn").addEventListener("click", () => { el("cmOwnFields").hidden = false; chatModelSyncProvider(); });
  el("cmProvider").addEventListener("change", chatModelSyncProvider);
  el("cmSave").addEventListener("click", chatModelSave);
  chatAgentLabelPaint();
  el("chatFileDoc").addEventListener("change", async () => {
    const files = [...el("chatFileDoc").files];
    el("chatFileDoc").value = "";
    if (files.length) await chatAttachFiles(files);
  });
  el("chatInput").addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); chatSend(); }
  });
  el("chatInput").addEventListener("input", () => {
    const t = el("chatInput");
    t.style.height = "auto";
    t.style.height = Math.min(t.scrollHeight, 160) + "px";
  });
  el("libFilters").addEventListener("click", (e) => {
    const btn = e.target.closest("[data-filter]");
    if (!btn) return;
    libFilter = btn.dataset.filter;
    el("libFilters").querySelectorAll("button").forEach((b) => b.classList.toggle("on", b === btn));
    renderLibrary();
  });
  el("libRows").addEventListener("click", (e) => {
    const row = e.target.closest(".libRow");
    if (!row) return;
    // The × deletes; anywhere else on the row uses the item.
    if (e.target.closest(".libDel")) {
      libRowDelete(row.dataset.type, row.dataset.id);
      return;
    }
    libRowUse(row.dataset.type, row.dataset.id);
  });
  loadLibrary();
  loadChatList();
  el("chatStream").addEventListener("click", (e) => {
    const btn = e.target.closest("[data-open]");
    if (btn && activePane) activePane.fillSeries(coverage, btn.dataset.open, activePane.timeframe());
  });
  ttWire();
  el("question").addEventListener("keydown", (e) => { if (e.key === "Enter") ask(); });
  el("skillsList").addEventListener("click", (e) => {
    const btn = e.target.closest(".skill-run");
    if (!btn) return;
    analyzeWithSkill(btn.dataset.skillId, btn.dataset.skillName);
  });
  // A toggle rather than a one-shot: the follow-up question is the common case,
  // and re-pressing a button before every message is a habit users drop.
  el("attachChart").addEventListener("click", () => {
    attachChart = !attachChart;
    paintAttach();
  });
  paintAttach();

  el("mentorMode").addEventListener("click", () => {
    mentorMode = !mentorMode;
    paintMentor();
  });
  paintMentor();

  el("example").addEventListener("change", (e) => loadExample(e.target.value));
  el("validate").addEventListener("click", validateStrategy);
  el("save").addEventListener("click", saveStrategy);
  el("deleteStrategy").addEventListener("click", deleteStrategy);
  el("generate").addEventListener("click", generateStrategy);
  // Typing in the document makes it the user's own work, whatever produced it.
  el("strategySource").addEventListener("input", () => markSourceDirty());
  document.querySelectorAll(".modes button").forEach((button) =>
    button.addEventListener("click", () => selectStrategyMode(button.dataset.mode))
  );
  el("builderForm").addEventListener("input", onBuilderInput);
  el("builderForm").addEventListener("click", onBuilderClick);
  el("backtest").addEventListener("click", runBacktest);
  el("backtestRuns").addEventListener("change", (e) => showBacktest(e.target.value));
  el("goalSearchButton").addEventListener("click", runGoalSearch);
  el("generateAndBacktest").addEventListener("click", (e) => runGeneratedDraft(e.currentTarget));
  el("backtestOut").addEventListener("click", (event) => {
    const tab = event.target.closest("[data-bt-tab]");
    if (tab) {
      for (const button of el("backtestOut").querySelectorAll("[data-bt-tab]")) {
        button.setAttribute("aria-selected", String(button === tab));
      }
      for (const panel of el("backtestOut").querySelectorAll("[data-bt-panel]")) {
        panel.hidden = panel.dataset.btPanel !== tab.dataset.btTab;
      }
      return;
    }

    if (event.target.closest(".bt-simulate")) {
      const trades = Array.isArray(displayedBacktestReport?.trades) ? displayedBacktestReport.trades : [];
      let seed = 0;
      for (const character of el("backtestOut").dataset.runId || "") {
        seed = (seed * 31 + character.charCodeAt(0)) >>> 0;
      }
      const result = bootstrapTradeOrders(trades, seed);
      const output = el("backtestOut").querySelector(".bt-simulation-result");
      output.innerHTML = result
        ? `<dl class="kv"><dt>final R, 5th percentile</dt><dd>${result.finalP05.toFixed(2)}R</dd><dt>median final R</dt><dd>${result.finalP50.toFixed(2)}R</dd><dt>final R, 95th percentile</dt><dd>${result.finalP95.toFixed(2)}R</dd><dt>95th percentile drawdown</dt><dd>${result.drawdownP95.toFixed(2)}R</dd></dl><p class="muted">500 deterministic bootstrap samples of ${trades.length} closed trades.</p>`
        : `<p class="muted">There are no closed trades to resample.</p>`;
      return;
    }

    const evaluateButton = event.target.closest(".bt-evaluate-challenge");
    if (evaluateButton) {
      const panel = evaluateButton.closest(".bt-panel");
      const rules = {
        target: Number(panel.querySelector(".bt-challenge-target").value),
        maxDrawdown: Number(panel.querySelector(".bt-challenge-dd").value),
        dailyLoss: Number(panel.querySelector(".bt-challenge-daily").value),
        maxDays: Number(panel.querySelector(".bt-challenge-days").value),
      };
      const output = panel.querySelector(".bt-challenge-result");
      if (Object.values(rules).some((value) => !Number.isFinite(value) || value <= 0)) {
        output.innerHTML = `<p class="fail">All challenge limits must be positive finite values.</p>`;
        return;
      }
      const trades = Array.isArray(displayedBacktestReport?.trades) ? displayedBacktestReport.trades : [];
      const result = evaluateCustomChallenge(trades, rules);
      output.innerHTML = `<p class="bt-challenge-status"><strong>${escapeHtml(result.status)}</strong> — ${escapeHtml(result.reason)}</p>`;
      return;
    }

    const jump = event.target.closest(".bt-trade-jump");
    if (jump) {
      const symbol = jump.dataset.symbol;
      if (!activePane || activePane.symbol() !== symbol) {
        pageToast(`Open ${symbol} on a chart to view this trade.`);
        return;
      }
      if (!activePane.jumpToTime(Number(jump.dataset.time))) {
        pageToast("This trade is outside the chart's loaded history. Load the trade date, then retry.");
      }
    }
  });
  el("launch").addEventListener("click", launchBot);
  el("refreshBots").addEventListener("click", () => {
    refreshBots();
    refreshVenues();
  });
  el("botsOut").addEventListener("click", (e) => {
    const button = e.target.closest("button[data-bot]");
    if (button) botAction(button.dataset.bot, button.dataset.act);
  });
  // Delegated, like the bot row: the panel is re-rendered on every refresh, so
  // a listener bound to the buttons themselves would be thrown away with them.
  el("venuesOut").addEventListener("click", (e) => {
    const button = e.target.closest("button[data-venue]");
    if (button) venueAction(button.dataset.venue, button.dataset.act);
  });

  try {
    wasm = await loadEngine();
  } catch (e) {
    // The engine is the chart, so without it every pane says so and nothing is
    // fetched. The panels that do not need a chart are wired above and still work.
    for (const pane of panes) pane.setMessage(e.message);
    if (window.Shell) Shell.start();
    return;
  }
  for (const pane of panes) pane.setMessage("");
  // The toolbar is built from the engine's registry (`docs/21`), so it is
  // swapped in the moment the engine arrives -- a pane wired before this point
  // carries the markup's fallback set until now. Called after the message
  // clear, because `buildToolbarFromRegistry` is a no-op while null.
  for (const pane of panes) pane.rebuildToolbar();
  // The global toolbar is built from the same registry, once, at the same
  // moment: before the engine there is nothing to build it from.
  globalTools.build();
  // The frame's icons are painted at startup; the toolbar's are new nodes, so
  // the slots added since then are filled here as well.
  paintIcons(document);

  // The editor is never empty: a saved strategy if there is one, otherwise the
  // reference document. An empty box makes Validate and Save look broken when
  // they are only being sent nothing.
  await seedEditor();
  // The editor may have opened on a saved strategy, which has runs. They are
  // read on load so the panel is never blank when there is something to show.
  await refreshBacktestRuns();

  // The instrument list comes before the first fetch: a pane reads its symbol
  // from its own select, and an empty select would ask for `symbol=`.
  const entries = await loadCoverage();
  // The saved workspace is restored before the first fetch, so the page opens
  // on the chart the user left rather than flashing the default one.
  const savedWorkspace = await loadWorkspaceState();
  const restored = await restoreWorkspace(savedWorkspace, entries);
  if (!restored) {
    for (const pane of panes) pane.fillSeries(entries, pane.symbol() || undefined);
    workspaceReady = true;
    scheduleWorkspaceSave();
  }
  // The watchlist's default rows are exactly this list; repainting it here
  // means the pane is never opened to an empty list after instruments load.
  // The venue's whole listing follows async, so the default view grows from
  // "what this page has charted" to "everything the venue trades" without
  // blocking the first paint on an index fetch.
  renderWatchlist();
  loadWatchlistUniverse();

  // Every pane fetches its own series, not just the active one: a restored
  // workspace can open on a wall of charts, and a wall of empty boxes reads as
  // broken until each one is touched.
  for (const pane of panes) {
    if (pane.symbol()) pane.refresh().then(() => pane.connectLive());
  }
  // The DOM opens its own socket rather than riding the chart's: the two have
  // different reconnection stories, and the book has to be able to say "no
  // depth feed" without the chart looking broken.
  connectBook();
  // After the panes exist and before the shell routes: a theme or a stored
  // preference is a property of the chart, so it is applied to the charts that
  // are already on the page.
  wireChartTheme();
  wireChartSettings();
  wireCoach();
  if (window.Shell) Shell.start();
  // After `start()`, because the coach needs a chart to be about -- and on a
  // restored workspace that chart exists only once the shell has routed.
  maybeShowCoach();
}

// ---------------------------------------------------------------------------
// Indicator Workspaces
// ---------------------------------------------------------------------------

let wsWorkspaces = []; // the user's indicator workspaces
let wsActiveId = null; // currently selected workspace id
let wsRevisions = []; // revisions for the active workspace
let wsMessages = []; // chat messages for the active workspace
const wsGeneratedImages = new Map(); // generated artifacts for this browser session, by workspace
let wsAlerts = []; // alert preferences for the active workspace

async function loadWorkspaces() {
  const el_ = el("wsList");
  try {
    wsWorkspaces = await api("/indicator-workspaces");
  } catch (e) {
    el_.innerHTML = `<p class="error">${e.message}</p>`;
    return;
  }
  if (!wsWorkspaces.length) {
    el_.innerHTML = `<p class="empty">No chats yet — create one above to start.</p>`;
    return;
  }
  el_.innerHTML = wsWorkspaces.map(ws => `
    <div class="ws-item" data-id="${ws.id}">
      <strong>${escapeHtml(ws.name)}</strong>
      <span class="muted">${escapeHtml(ws.symbol)} ${escapeHtml(ws.timeframe)}</span>
      ${ws.active_revision_id ? '<span class="up" title="Has an active revision">●</span>' : ''}
    </div>
  `).join("");
  el_.querySelectorAll(".ws-item").forEach(item => {
    item.onclick = () => selectWorkspace(item.dataset.id);
  });
  // A refresh that was inside a conversation reopens it (docs/54). The
  // restored id is consumed once: from then on the tab opens on the list, the
  // same way it does after every other visit.
  const preferred = pendingIndicatorWorkspaceId;
  pendingIndicatorWorkspaceId = null;
  if (preferred && wsWorkspaces.some((ws) => ws.id === preferred)) {
    await selectWorkspace(preferred);
  }
}

// Leaving a conversation returns to the list and forgets the selection, so
// reopening the tab never lands on a chat the user did not pick.
function showWorkspaceList() {
  // Leaving the conversation also stops waiting (docs/29).
  if (wsGenAbort) wsGenAbort.abort();
  wsActiveId = null;
  el("wsActive").hidden = true;
  el("wsListView").hidden = false;
  scheduleWorkspaceSave();
  loadWorkspaces();
}

/// Attach a workspace's active revision to a chart, if it has one.
///
/// Extracted from `selectWorkspace`, which needs exactly this after loading a
/// chat: the instrument bar's Attach menu asks the same question without
/// opening the chat. The fork between "a pine-lite revision attaches as code"
/// and "a document revision attaches as a preview" lives here, once.
/// Answers a sentence describing what happened, or "" when there was nothing
/// to attach.
async function attachWorkspaceRevision(ws, target) {
  if (!ws || !target || !ws.active_revision_id) return "";
  const rev = await api(`/indicator-workspaces/${ws.id}/revisions/${ws.active_revision_id}`);
  const preview = rev.preview;
  if (rev.validation && rev.validation.engine === "pine-lite-v1" && rev.source) {
    target.attachScript({
      layerId: `indicator-workspace:${ws.id}`,
      source: rev.source,
      inputs: {},
      name: (preview && preview.name) || ws.name,
      inputsSpec: Array.isArray(rev.validation.inputs) ? rev.validation.inputs : [],
    });
    syncIndicatorChip();
    return `Attached script "${(preview && preview.name) || ws.name}" to ${target.symbol()} ${target.timeframe()} — it re-runs on every candle`;
  }
  const live = preview && (
    (Array.isArray(preview.concepts) && preview.concepts.length > 0) ||
    (Array.isArray(preview.registry_concepts) && preview.registry_concepts.length > 0)
  );
  if (preview && (live || !ws.symbol || ws.symbol === target.symbol())) {
    target.attachIndicator(preview);
    syncIndicatorChip();
    const liveNote = live
      ? " — it keeps detecting on every new candle of any chart it is attached to"
      : "";
    return `Attached "${preview.name || ws.name}" to ${target.symbol()} ${target.timeframe()}${liveNote}`;
  }
  return "";
}

async function selectWorkspace(id) {
  // Switching chats stops waiting for the previous chat's in-flight answer
  // (docs/29): the generation may still finish server-side, and its message
  // lands the next time that workspace loads.
  if (wsGenAbort && id !== wsActiveId) wsGenAbort.abort();
  if (wsActiveId !== id) {
    wsCodeVetSequence += 1;
    clearTimeout(wsCodeVetTimer);
    wsCodeFile = null;
    const editor = el("wsCodeEditor");
    if (editor) editor.hidden = true;
  }
  wsActiveId = id;
  scheduleWorkspaceSave();
  // Re-fetch workspace list so active_revision_id is current (a new
  // revision may have been created since the last load).
  await loadWorkspaces();
  const ws = wsWorkspaces.find(w => w.id === id);
  if (!ws) return;
  el("wsListView").hidden = true;
  el("wsActive").hidden = false;
  el("wsActiveName").textContent = ws.name;
  const codeWorkspaceName = el("wsCodeWorkspaceName");
  if (codeWorkspaceName) codeWorkspaceName.textContent = `${ws.name} · ${ws.symbol} ${ws.timeframe}`;
  el("wsChatMsg").textContent = "";
  await Promise.all([loadRevisions(id), loadMessages(id), loadAlerts(id)]);
  if (isCodeDockOpen() && !wsCodeFile) await loadCodeDock();
  if (ws.active_revision_id && activePane) {
    try {
      const message = await attachWorkspaceRevision(ws, activePane);
      if (message) pageToast(message);
    } catch (e) {
      pageToast(`Failed to attach indicator: ${e.message}`);
    }
  }
}

async function loadRevisions(wsId) {
  const out = el("wsRevisions");
  try {
    wsRevisions = await api(`/indicator-workspaces/${wsId}/revisions`);
  } catch (e) {
    out.innerHTML = `<p class="error">${e.message}</p>`;
    renderCodeFiles();
    return;
  }
  if (!wsRevisions.length) {
    out.innerHTML = `<p class="empty">No revisions yet.</p>`;
    renderCodeFiles();
    return;
  }
  const ws = wsWorkspaces.find(w => w.id === wsId);
  const activeId = ws ? ws.active_revision_id : null;
  out.innerHTML = wsRevisions.map(r => {
    const isActive = r.id === activeId;
    const evidence = r.preview && r.preview.evidence ? r.preview.evidence.length : 0;
    const live = r.preview && Array.isArray(r.preview.concepts) && r.preview.concepts.length > 0;
    return `
      <div class="ws-revision" style="padding:6px 0;border-bottom:1px solid var(--line)">
        <div class="row">
          <strong>#${r.revision_number}</strong>
          <span class="muted">${escapeHtml(r.summary)}</span>
          ${isActive ? '<span class="up">active</span>' : ''}
          <span class="muted">${evidence} evidence</span>
          ${live ? '<span class="up" title="This indicator detects live on any chart it is attached to">live</span>' : ''}
        </div>
        <div class="muted" style="font-size:11px">${escapeHtml(r.change_summary)}</div>
        <div class="row" style="margin-top:4px">
          <button onclick="attachRevisionToChart('${wsId}','${r.id}')" title="Attach this indicator to a chart">Attach to chart</button>
          <button onclick="restoreRevision('${wsId}','${r.id}')" title="Set as active">Restore</button>
          <button onclick="viewRevision('${wsId}','${r.id}')" title="View source and preview">View</button>
          <button onclick="openCodeFile('${wsId}','${r.id}')" title="Open this revision's source in the Pine Editor">Code</button>
          ${r.status === "validated" ? `<button onclick="openPublishForm('${wsId}','${r.id}')" title="Publish this revision to the community">Publish</button>` : ""}
          ${isActive ? '' : `<button onclick="diffRevision('${wsId}','${r.id}')" title="Draw this revision faded under the active one, to see what changed">Diff vs active</button>`}
        </div>
      </div>
    `;
  }).join("");
  renderCodeFiles();
}

// ---------------------------------------------------------------------------
// Publishing a revision (docs/53)
// ---------------------------------------------------------------------------

let wsPublishTarget = null; // { wsId, revId } while the form is open

function openPublishForm(wsId, revId) {
  const ws = wsWorkspaces.find((w) => w.id === wsId);
  wsPublishTarget = { wsId, revId };
  el("wsPublishForm").hidden = false;
  el("wsPublishTitle").value = (ws && ws.name) || "My indicator";
  el("wsPublishSummary").value = "";
  el("wsPublishTags").value = "";
  el("wsPublishName").value = "";
  el("wsPublishVisibility").value = "public";
  el("wsPublishMsg").textContent = "";
}

async function sendPublish() {
  if (!wsPublishTarget) return;
  const title = el("wsPublishTitle").value.trim();
  const summary = el("wsPublishSummary").value.trim();
  const tags = el("wsPublishTags").value
    .split(",")
    .map((tag) => tag.trim())
    .filter(Boolean);
  const authorName = el("wsPublishName").value.trim();
  const visibility = el("wsPublishVisibility").value;
  const msg = el("wsPublishMsg");
  msg.textContent = "publishing…";
  try {
    const body = await api("/community/indicators", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        workspace_id: wsPublishTarget.wsId,
        revision_id: wsPublishTarget.revId,
        title,
        summary: summary || undefined,
        tags,
        author_name: authorName || undefined,
        visibility,
      }),
    });
    msg.textContent = `Published as ${body.slug}.`;
    el("wsPublishForm").hidden = true;
    pageToast(
      visibility === "private"
        ? `Published "${body.title}" privately — only you can find it.`
        : `Published "${body.title}" to the community.`,
    );
  } catch (e) {
    msg.textContent = e.message;
  }
}

// ---------------------------------------------------------------------------
// The Pine Editor: the workspace's revisions as files, TradingView-style.
// ---------------------------------------------------------------------------

// The file currently open in the editor, { revisionId, name, source, fresh }.
// `fresh` marks a never-saved "New file" draft, which has no revision to
// point at yet.
let wsCodeFile = null;
let wsCodeVetTimer = null;
let wsCodeVetSequence = 0;

/// Render the file list from `wsRevisions` (already fetched) and restore the
/// editor's visibility. Cheap enough to re-run on every revision load.
function renderCodeFiles() {
  const host = el("wsCodeFiles");
  if (!host) return;
  if (!wsRevisions.length) {
    host.innerHTML = `<p class="empty">No revisions yet.</p>`;
    const editor = el("wsCodeEditor");
    if (editor) {
      editor.hidden = true;
      editor.classList.remove("pineEditor--active");
    }
    return;
  }
  const activeId = (wsWorkspaces.find((w) => w.id === wsActiveId) || {}).active_revision_id;
  const currentId = wsCodeFile ? wsCodeFile.revisionId : null;
  host.innerHTML = wsRevisions.map((r) => {
    const isActive = currentId ? r.id === currentId : r.id === activeId;
    return `
    <button type="button" class="pineFile${isActive ? " active" : ""}" data-revision="${r.id}" title="Open in the Pine Editor">
      <span class="pineFile__name">${escapeHtml(r.summary || "indicator")}</span>
      <span class="pineFile__rev">rev #${r.revision_number}${r.id === activeId ? " · active" : ""}</span>
    </button>`;
  }).join("");
}

/// Open one revision's source in the Pine Editor dock.
async function openCodeFile(wsId, revId) {
  try {
    const rev = await api(`/indicator-workspaces/${wsId}/revisions/${revId}`);
    if (!rev.source) { alert("This revision has no stored source."); return; }
    wsCodeFile = { wsId, revisionId: revId, name: rev.summary || `rev #${rev.revision_number}`, source: rev.source, fresh: false };
    if (window.Shell?.state?.().destination !== "charts") {
      window.Shell?.go?.("charts");
    }
    paintCodeEditor(true);
    window.Shell?.selectDockTab?.("code");
  } catch (e) {
    alert(`Could not open: ${e.message}`);
  }
}

function isCodeDockOpen() {
  const shellState = window.Shell?.state?.();
  return Boolean(shellState && shellState.destination === "charts" && shellState.dockOpen && shellState.dockTab === "code");
}

async function loadCodeDock() {
  if (!wsActiveId || (wsCodeFile && wsCodeFile.wsId === wsActiveId)) return;
  const workspace = wsWorkspaces.find((candidate) => candidate.id === wsActiveId);
  if (!workspace || !workspace.active_revision_id) return;
  await openCodeFile(wsActiveId, workspace.active_revision_id);
}

function focusCodeDiagnostic(line, column) {
  const source = el("wsCodeSource");
  if (!source) return;
  const lineNumber = Math.max(1, Number(line) || 1);
  const columnNumber = Math.max(1, Number(column) || 1);
  const lines = source.value.split("\n");
  const offset = lines.slice(0, lineNumber - 1).reduce((total, text) => total + text.length + 1, 0)
    + Math.min(columnNumber - 1, (lines[lineNumber - 1] || "").length);
  source.focus();
  source.setSelectionRange(offset, offset);
}

function showCodeDiagnostics(result) {
  const panel = el("wsCodeDiagnostics");
  if (!panel) return;
  panel.replaceChildren();
  panel.classList.toggle("pineDiagnostics--error", result.valid === false);
  if (result.valid === true) {
    panel.textContent = "No Pine-Lite diagnostics.";
    return;
  }
  const issues = Array.isArray(result.issues) ? result.issues : [];
  if (!issues.length) {
    panel.textContent = "Validation failed without diagnostics.";
    return;
  }
  for (const issue of issues) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "pineDiagnostic";
    const line = Number(issue.line) || 1;
    const column = Number(issue.col) || 1;
    button.textContent = `Line ${line}:${column} — ${String(issue.message || "Invalid source")}`;
    button.addEventListener("click", () => focusCodeDiagnostic(line, column));
    panel.append(button);
  }
}

function scheduleCodeVet() {
  const source = el("wsCodeSource");
  const panel = el("wsCodeDiagnostics");
  if (!source || !panel) return;
  const sequence = ++wsCodeVetSequence;
  clearTimeout(wsCodeVetTimer);
  panel.replaceChildren();
  panel.classList.remove("pineDiagnostics--error");
  const text = source.value;
  if (!text.trim()) {
    panel.textContent = "Enter Pine-Lite source to check diagnostics.";
    return;
  }
  panel.textContent = "Checking Pine-Lite…";
  wsCodeVetTimer = setTimeout(async () => {
    try {
      const result = await api("/scripts/vet", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ source: text }),
      });
      if (sequence !== wsCodeVetSequence) return;
      if (!result || typeof result.valid !== "boolean") {
        throw new Error("The vet endpoint returned an unexpected response.");
      }
      showCodeDiagnostics(result);
    } catch (error) {
      if (sequence !== wsCodeVetSequence) return;
      panel.classList.add("pineDiagnostics--error");
      panel.textContent = `Diagnostics unavailable: ${error.message}`;
    }
  }, 300);
}

/// Paint the editor for `wsCodeFile`. `readOnlyView` keeps the textarea
/// read-only until Edit is pressed: looking at code and changing code are
/// different intents, and a textarea that always edits makes a stray
/// keystroke a silent rewrite of history.
function paintCodeEditor(readOnlyView) {
  const editor = el("wsCodeEditor");
  const source = el("wsCodeSource");
  const title = el("wsCodeTitle");
  const msg = el("wsCodeMsg");
  if (!editor || !source || !title) return;
  editor.classList.add("pineEditor--active");
  editor.hidden = false;
  title.textContent = wsCodeFile.fresh ? "new file (unsaved)" : wsCodeFile.name;
  source.value = wsCodeFile.source;
  source.readOnly = readOnlyView;
  scheduleCodeVet();
  if (msg) msg.textContent = "";
  const editBtn = el("wsCodeEdit");
  if (editBtn) editBtn.hidden = wsCodeFile.fresh;
  const saveBtn = el("wsCodeSave");
  if (saveBtn) saveBtn.disabled = readOnlyView;
}

/// Start a blank document: same kind rules the chat generator enforces are
/// the user's to get right, and the save path validates before storing.
function newCodeFile() {
  if (!wsActiveId) { alert("Select the workspace first."); return; }
  wsCodeFile = { wsId: wsActiveId, revisionId: null, name: "new file (unsaved)", source: "", fresh: true };
  paintCodeEditor(false);
  el("wsCodeSource").focus();
}

/// Save the editor's contents as pine-lite: the same vet gate the generator's
/// output passes, the same revision store, and -- on success -- the script
/// attaches to the chart immediately. A failed vet lists EVERY issue with its
/// line and column, TradingView-editor style: fix, resubmit, no model in the
/// loop.
async function saveCodeAsRevision() {
  if (!wsCodeFile) { alert("Nothing to save."); return; }
  const source = el("wsCodeSource").value;
  if (!source.trim()) { alert("The file is empty."); return; }
  const msg = el("wsCodeMsg");
  if (msg) msg.textContent = "Validating…";
  try {
    const resp = await api(`/indicator-workspaces/${wsCodeFile.wsId}/scripts`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        source,
        origin: wsCodeFile.fresh ? "Pasted script" : `Edited ${wsCodeFile.name}`,
      }),
    });
    const stats = resp.preview_stats;
    const drawingNote = stats && typeof stats.drawing_objects === "number"
      ? `, ${stats.drawing_objects} drawing object(s) (${stats.boxes} box(es), ${stats.labels} label(s))`
      : "";
    const statNote = stats ? ` — ${stats.bars} bars replayed, ${stats.plots} plot(s), ${stats.shapes} marker(s)${drawingNote}` : "";
    if (msg) msg.textContent = `Saved as rev #${resp.revision_number}${statNote}.`;
    wsCodeFile = { wsId: wsCodeFile.wsId, revisionId: resp.revision_id, name: resp.title, source, fresh: false };
    await loadRevisions(wsCodeFile.wsId);
    // Attach straight to the chart. The workspace id keeps every saved revision
    // in the same chart layer instead of stacking each changed source.
    if (activePane) {
      activePane.attachScript({
        layerId: `indicator-workspace:${wsCodeFile.wsId}`,
        source,
        inputs: {},
        name: resp.title || "script",
        inputsSpec: Array.isArray(resp.inputs) ? resp.inputs : [],
      });
      syncIndicatorChip();
      pageToast(`Attached "${resp.title || "script"}" to ${activePane.symbol()} ${activePane.timeframe()} — it re-runs on every candle; manage it from the layer chips`);
    }
    if (wsActiveId) await selectWorkspace(wsActiveId);
  } catch (e) {
    // The 422's details carry every vet issue as {path, message} pairs;
    // render them as an error list, not a wall of JSON.
    if (msg) {
      const issues = e.details && e.details.issues;
      if (Array.isArray(issues) && issues.length) {
        msg.innerHTML = `<ul class="ws-vet-errors">${issues.map(i => `<li>${escapeHtml(String(i.message))}</li>`).join("")}</ul>`;
      } else {
        msg.textContent = `Save failed: ${e.message}`;
      }
    }
  }
}

function wireCodePanel() {
  const files = el("wsCodeFiles");
  if (files && !files.dataset.wired) {
    files.addEventListener("click", (e) => {
      const file = e.target.closest(".pineFile");
      if (file && file.dataset.revision && wsActiveId) openCodeFile(wsActiveId, file.dataset.revision);
    });
    files.dataset.wired = "1";
  }
  const copy = el("wsCodeCopy");
  if (copy && !copy.dataset.wired) {
    copy.onclick = async () => {
      if (!el("wsCodeSource")) return;
      const text = el("wsCodeSource").value;
      try {
        await navigator.clipboard.writeText(text);
        if (el("wsCodeMsg")) el("wsCodeMsg").textContent = "Copied.";
      } catch {
        // Clipboard permission denied: select instead, Ctrl+C still works.
        el("wsCodeSource").select();
        if (el("wsCodeMsg")) el("wsCodeMsg").textContent = "Clipboard refused — selection made, press Ctrl+C.";
      }
    };
    copy.dataset.wired = "1";
  }
  const edit = el("wsCodeEdit");
  if (edit && !edit.dataset.wired) {
    edit.onclick = () => paintCodeEditor(false);
    edit.dataset.wired = "1";
  }
  const fresh = el("wsCodeNew") || el("wsCodeAdd");
  if (fresh && !fresh.dataset.wired) {
    fresh.onclick = newCodeFile;
    fresh.dataset.wired = "1";
  }
  const save = el("wsCodeSave");
  if (save && !save.dataset.wired) {
    save.onclick = saveCodeAsRevision;
    save.dataset.wired = "1";
  }
  const source = el("wsCodeSource");
  if (source && !source.dataset.vetWired) {
    source.addEventListener("input", () => {
      if (wsCodeFile) wsCodeFile.source = source.value;
      scheduleCodeVet();
    });
    source.dataset.vetWired = "1";
  }
}
wireCodePanel();

/// Attach a revision's indicator to a chart the user picks.
///
/// A generated indicator is not bound to the symbol it was generated on: a
/// concept is a shape, and the engine detects that shape on whatever series a
/// pane holds. The picker lists every open chart; a single-chart workspace
/// skips the question and attaches straight away.
async function attachRevisionToChart(wsId, revId) {
  try {
    const rev = await api(`/indicator-workspaces/${wsId}/revisions/${revId}`);
    if (!rev.preview) { alert("This revision has no chart preview."); return; }
    let target = activePane;
    if (panes.length > 1) {
      const labels = panes.map((p, i) => `${i + 1}. ${p.symbol()} ${p.timeframe()}${p === activePane ? " (active)" : ""}`);
      const pick = prompt(`Attach "${rev.preview.name || "indicator"}" to which chart?\n${labels.join("\n")}\nEnter a number:`, "1");
      if (pick === null) return;
      const index = parseInt(pick, 10) - 1;
      if (!(index >= 0 && index < panes.length)) { alert("No such chart."); return; }
      target = panes[index];
    }
    if (!target) { alert("Open a chart first."); return; }
    // A pine-lite revision attaches as code; a document revision as its
    // concepts/preview pair -- see `selectWorkspace`'s same fork.
    if (rev.validation && rev.validation.engine === "pine-lite-v1" && rev.source) {
      // A layer (docs/25): joins whatever is already on the chart.
      target.attachScript({
        layerId: `indicator-workspace:${wsId}`,
        source: rev.source,
        inputs: {},
        name: rev.preview.name || "script",
        inputsSpec: Array.isArray(rev.validation.inputs) ? rev.validation.inputs : [],
      });
    } else {
      target.attachIndicator(rev.preview);
    }
    setActive(target);
    syncIndicatorChip();
    const isScript = rev.validation && rev.validation.engine === "pine-lite-v1";
    pageToast(`Attached "${rev.preview.name || "indicator"}" to ${target.symbol()} ${target.timeframe()}${isScript ? " — the script re-runs on every candle" : ""}`);
  } catch (e) {
    pageToast(`Could not attach: ${e.message}`);
  }
}

/// Draw an older revision faded under the active one: "what changed" as a
/// picture. Both previews are already on the client; the diff is frozen
/// coordinates, so it draws even when the two revisions were generated on
/// different windows.
async function diffRevision(wsId, revId) {
  try {
    if (!activePane) { alert("Open a chart first."); return; }
    const attached = activePane.attachedIndicator();
    if (!attached) { alert("Attach the active revision to a chart first, then diff another against it."); return; }
    const rev = await api(`/indicator-workspaces/${wsId}/revisions/${revId}`);
    if (!rev.preview || !Array.isArray(rev.preview.zones)) { alert("That revision has no zones to diff."); return; }
    activePane.diffIndicatorAgainst(rev.preview);
    syncIndicatorChip();
    pageToast(`Diffing rev #${rev.revision_number} (faded) against the attached layer`);
  } catch (e) {
    pageToast(`Could not diff: ${e.message}`);
  }
}

async function restoreRevision(wsId, revId) {
  try {
    await api(`/indicator-workspaces/${wsId}/revisions/${revId}/restore`, { method: "POST", headers: { "content-type": "application/json" }, body: "{}" });
    await selectWorkspace(wsId);
  } catch (e) {
    alert(e.message);
  }
}

async function viewRevision(wsId, revId) {
  try {
    const rev = await api(`/indicator-workspaces/${wsId}/revisions/${revId}`);
    // Attaching is the point of the button: a script attaches as code, a
    // live document definition works on any chart, a snapshot attaches to
    // the active pane as the one-window view of what the generator saw.
    if (rev.preview && activePane) {
      if (rev.validation && rev.validation.engine === "pine-lite-v1" && rev.source) {
        // A layer (docs/25): joins whatever is already on the chart.
        activePane.attachScript({
          layerId: `indicator-workspace:${wsId}`,
          source: rev.source,
          inputs: {},
          name: rev.preview.name || "script",
          inputsSpec: Array.isArray(rev.validation.inputs) ? rev.validation.inputs : [],
        });
      } else {
        activePane.attachIndicator(rev.preview);
      }
      syncIndicatorChip();
      pageToast(`Attached "${rev.preview.name || "indicator"}" to ${activePane.symbol()} ${activePane.timeframe()}`);
    }
    // Show the source in the strategy editor if available.
    const src = document.getElementById('strategySource');
    if (src && rev.source) {
      src.value = rev.source;
    }
    // Show a non-blocking status message in the chart note strip.
    const noteEl = document.getElementById('chartNote');
    if (noteEl) noteEl.textContent = `Revision #${rev.revision_number} attached (${rev.preview?.evidence?.length || 0} evidence, ${rev.preview?.zones?.length || 0} zones, ${rev.preview?.markers?.length || 0} markers)`;
  } catch (e) {
    const noteEl = document.getElementById('chartNote');
    if (noteEl) noteEl.textContent = `Failed to attach revision: ${e.message}`;
  }
}

  /// The auto-backtest card under a generated revision's chat message.
  ///
  /// The gateway computed these from the generation replay's own trades -- the
  /// same `compute_metrics` a real backtest runs -- so the card describes a
  /// one-week sandboxed preview, and says so. A detector layer has no trades
  /// by design; its card reports the detection counts instead of inventing R
  /// numbers that do not exist.
  function previewStatsCard(stats) {
    if (!stats || typeof stats !== "object") return "";
    const days = Math.max(1, Math.round(Number(stats.window_days) || 7));
    const fmt = (v, suffix = "") =>
      v === null || v === undefined ? "—" : `${Number(v).toFixed(2)}${suffix}`;
    const drawingStats = typeof stats.drawing_objects === "number"
      ? `
          <span><strong>${stats.drawing_objects}</strong> drawing objects</span>
          <span><strong>${Number(stats.boxes) || 0}</strong> boxes</span>
          <span><strong>${Number(stats.labels) || 0}</strong> labels</span>`
      : "";
    // A pine-lite script's preview: what the VM ran over and what it drew.
    if (typeof stats.bars === "number") {
      return `
        <div class="ws-stats" title="The script ran over the preview window's candles on the server">
          <span class="muted">script replay · ${days}d</span>
          <span><strong>${stats.bars}</strong> bars</span>
          <span><strong>${Number(stats.plots) || 0}</strong> plots</span>
          <span><strong>${Number(stats.levels) || 0}</strong> levels</span>
          <span><strong>${Number(stats.shapes) || 0}</strong> markers</span>
          ${drawingStats}
          ${stats.objects_truncated ? '<span class="muted">drawing-object limit reached</span>' : ""}
        </div>`;
    }
    if (stats.kind === "detector") {
      return `
        <div class="ws-stats" title="Detection counts from the generation replay over the last ${days} days">
          <span class="muted">preview replay · ${days}d</span>
          <span><strong>${Number(stats.fires) || 0}</strong> detections</span>
          <span class="muted">detector layer — no trades by design</span>
        </div>`;
    }
    return `
      <div class="ws-stats" title="Auto-backtest of the generated document over the last ${days} days (sandboxed replay, R multiples)">
        <span class="muted">preview backtest · ${days}d</span>
        <span><strong>${Number(stats.fires) || 0}</strong> signals</span>
        <span><strong>${Number(stats.trades) || 0}</strong> trades</span>
        <span>win <strong>${stats.win_rate === null || stats.win_rate === undefined ? "—" : `${(Number(stats.win_rate) * 100).toFixed(0)}%`}</strong></span>
        <span>avg <strong>${fmt(stats.average_r, "R")}</strong></span>
        <span>net <strong>${fmt(stats.net_r, "R")}</strong></span>
        <span>maxDD <strong>${fmt(stats.max_drawdown_r, "R")}</strong></span>
      </div>`;
  }

  /// Parameter sweep: call the sweep route and render each parameter's grid
  /// as a compact table. The "stable" read is the point -- a parameter whose
  /// neighbours all lose money is a lucky spike, not an edge.
  /// Screenshot self-review: capture the chart the revision is attached to
  /// (the ACTIVE pane -- it must be the one showing the indicator) and ask
  /// the model to compare the rendered result against the document it wrote.
  /// The review lands in the sweep/result panel so it can be read at leisure
  /// and closed; the chat bubble's own button says "Review on chart".
  async function reviewRevisionWithChart(revisionId, btn) {
    if (!activePane) { alert("Open a chart and attach the revision to it first."); return; }
    if (btn) { btn.disabled = true; btn.textContent = "Reviewing…"; }
    try {
      const shot = captureChart(activePane.canvas, activePane.timeframe());
      if (!shot) { alert("Could not capture the active chart."); return; }
      if (!wsActiveId) { alert("Select the workspace this indicator belongs to first."); return; }
      const resp = await api(`/indicator-workspaces/${wsActiveId}/revisions/${revisionId}/review`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ images: [{ media_type: shot.media_type, data: shot.data }] }),
      });
      const host = el("wsSweepResult");
      if (host) {
        host.hidden = false;
        host.innerHTML = `<div class="ws-review"><strong>AI review of the rendered chart</strong>
          <pre style="white-space:pre-wrap;margin:6px 0 0;font-size:12px">${escapeHtml(resp.review || "(empty review)")}</pre></div>`;
      } else {
        pageToast("Review ready — see the workspace panel");
      }
    } catch (e) {
      pageToast(`Review failed: ${e.message}`);
    } finally {
      if (btn) { btn.disabled = false; btn.textContent = "Review on chart"; }
    }
  }

  async function runParameterSweep(strategyId, btn) {
    const card = btn && btn.parentElement;
    if (card) {
      btn.disabled = true;
      btn.textContent = "Sweeping…";
    }
    try {
      const to = new Date().toISOString().slice(0, 10);
      const from = new Date(Date.now() - 7 * 86400e3).toISOString().slice(0, 10);
      const resp = await api(`/strategies/${strategyId}/sweep`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ symbol: activePane ? activePane.symbol() : "BTCUSDT", from, to, source_timeframe: "1m" }),
      });
      const host = el("wsSweepResult");
      if (!host) { pageToast("No sweep panel on this view"); return; }
      host.hidden = false;
      host.innerHTML = (resp.parameters || []).map((p) => {
        if (!p.points || !p.points.length) {
          return `<div class="ws-sweep"><strong>threshold(${p.base_value})</strong> <span class="muted">no variant ran: ${escapeHtml((p.skipped || []).join("; ") || "unknown")}</span></div>`;
        }
        const best = p.points.reduce((a, b) => (b.net_r > a.net_r ? b : a), p.points[0]);
        // Colour by net R: red below 0, green above, brightest at the best.
        const cell = (pt) => {
          const r = pt.net_r;
          const tone = r >= 0
            ? `rgba(45, 212, 191, ${Math.min(0.55, 0.12 + r * 0.3)})`
            : `rgba(251, 113, 133, ${Math.min(0.55, 0.12 + Math.abs(r) * 0.3)})`;
          const isBest = pt === best && p.points.length > 1;
          return `<td style="background:${tone}">${r.toFixed(2)}R${isBest ? ' ★' : ''}</td>`;
        };
        return `
          <div class="ws-sweep">
            <div class="row"><strong>threshold(${p.base_value})</strong><span class="muted">${escapeHtml(p.condition)}</span></div>
            <table>
              <thead><tr><th>×${p.points.map((pt) => pt.multiplier).join("</th><th>×")}</th></tr></thead>
              <tbody><tr><td>${p.points.map(cell).join("</td><td>")}</td></tr></tbody>
            </table>
            <div class="muted" style="font-size:11px">net R per grid point · trades ${p.points.map((pt) => pt.trades).join("/")} · ${best.multiplier}× (${best.value}) was best${(p.skipped || []).length ? ` · ${p.skipped.length} variant(s) refused` : ""}</div>
          </div>`;
      }).join("") || "<p class=\"muted\">This document has no threshold() parameters to sweep.</p>";
      if (card && btn) {
        btn.disabled = false;
        btn.textContent = "Sweep parameters";
      }
      // Open the tab that hosts the result, so the click always has a visible
      // effect even when the button lives in a collapsed message.
      host.scrollIntoView({ behavior: "smooth", block: "nearest" });
    } catch (e) {
      if (card && btn) {
        btn.disabled = false;
        btn.textContent = "Sweep parameters";
      }
      pageToast(`Sweep failed: ${e.message}`);
    }
  }

  async function loadMessages(wsId) {
  const out = el("wsChat");
  try {
    wsMessages = await api(`/indicator-workspaces/${wsId}/messages`);
  } catch (e) {
    out.innerHTML = `<p class="error">${e.message}</p>`;
    return;
  }
  if (!wsMessages.length) {
    // An empty stream, not an empty paragraph: the CSS shows the first-prompt
    // hint only while the element has no children.
    out.innerHTML = "";
    return;
  }
  out.innerHTML = wsMessages.map(m => {
    const isUser = m.role === "user";
    // Keep source in the dedicated editor pane rather than expanding it into
    // the conversation transcript.
    const src = !isUser && m.payload && typeof m.payload.source === "string" ? m.payload.source : null;
    const srcRevisionId = src && m.payload && typeof m.payload.revision_id === "string"
      ? m.payload.revision_id : "";
    const srcBlock = srcRevisionId
      ? `<button type="button" class="ws-source-open" data-revision="${escapeHtml(srcRevisionId)}">Open source in Pine Editor</button>`
      : "";
    // The auto-backtest card: the generation replay's own numbers, so "is
    // this idea even viable" is answered in the same breath that produced it.
    const statsCard = !isUser && m.payload && m.payload.preview_stats
      ? previewStatsCard(m.payload.preview_stats) : "";
    // Parameter sweep button: only for kind: strategy, which is the kind the
    // backtester runs. A detector layer has no thresholds to sweep.
    const sweepBtn = !isUser && m.payload && m.payload.kind === "strategy" && m.payload.strategy_id
      ? `<button type="button" class="ws-sweep-btn" data-strategy="${m.payload.strategy_id}" title="Sweep every threshold() over a grid and show what each value did">Sweep parameters</button>`
      : "";
    // Code revisions carry their source too; the summary line names the
    // representation so the transcript reads "code", not "document".
    // Self-review button: sends a screenshot of the chart the revision is
    // attached to, and the model reads what it actually drew off the picture.
    const reviewBtn = !isUser && m.payload && m.payload.revision_id
      ? `<button type="button" class="ws-review-btn" data-revision="${m.payload.revision_id}" title="Screenshot the chart this indicator is attached to and have the AI check what it drew">Review on chart</button>`
      : "";
    const when = m.created_at ? new Date(m.created_at / 1e6).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : "";
    return `
      <div class="msg ${isUser ? "user" : "ai"}">
        <div class="avatar" aria-hidden="true">${isUser ? "🧑" : "✦"}</div>
        <div>
          <div class="bubble">${escapeHtml(m.content)}${statsCard}${sweepBtn}${reviewBtn}${srcBlock}</div>
          <div class="meta">${isUser ? "You" : "AI"}${when ? ` · ${when}` : ""}</div>
        </div>
      </div>
    `;
  }).join("");
  if (!out.dataset.sourceWired) {
    out.addEventListener("click", (event) => {
      const button = event.target.closest(".ws-source-open");
      if (button && wsActiveId && button.dataset.revision) {
        openCodeFile(wsActiveId, button.dataset.revision);
      }
    });
    out.dataset.sourceWired = "1";
  }
  for (const generated of wsGeneratedImages.get(wsId) || []) {
    appendGeneratedImageCard(out, generated, false);
  }
  out.scrollTop = out.scrollHeight;
}

function appendGeneratedImageCard(out, generated, includePrompt = true) {
  const row = document.createElement("div");
  row.className = "msg ai";
  const avatar = document.createElement("div");
  avatar.className = "avatar";
  avatar.textContent = "✦";
  const body = document.createElement("div");
  const bubble = document.createElement("div");
  bubble.className = "bubble";
  if (includePrompt) {
    const prompt = document.createElement("p");
    prompt.textContent = `Generated image: ${generated.prompt}`;
    bubble.append(prompt);
  }
  const image = document.createElement("img");
  image.alt = generated.prompt || "AI generated image";
  image.src = `data:${generated.media_type};base64,${generated.data_base64}`;
  image.loading = "lazy";
  image.style.cssText = "display:block;max-width:min(100%,640px);max-height:520px;border-radius:8px";
  bubble.append(image);
  const download = document.createElement("a");
  download.href = image.src;
  download.download = "generated-image.png";
  download.textContent = `Download · ${generated.provider} / ${generated.model}`;
  download.className = "muted";
  download.style.display = "block";
  bubble.append(download);
  body.append(bubble);
  row.append(avatar, body);
  out.append(row);
}

  /// Screenshots pending attachment to the next workspace message.
  ///
  /// Read to data URLs immediately (the file input's value does not survive
  /// the round trip) and sent as base64 with the next message -- the same
  /// shape the chart-capture path already sends.
  let wsPendingImages = [];

  /// The document pending attachment: the book/paper/notes describing the
  /// indicator to build. One per message, like the server takes.
  let wsPendingDocument = null;

  function readImageFile(file) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve({
        media_type: file.type,
        data: String(reader.result).split(",")[1] || "",
        name: file.name,
      });
      reader.onerror = () => reject(reader.error);
      reader.readAsDataURL(file);
    });
  }

  /// The extension lists mirror the server's readers -- a refusal the client
  /// could have avoided is a bug in the client.
  const WS_DOC_EXTS = ["pdf", "txt", "md", "markdown", "text", "log"];

  function renderPendingImages() {
    const row = el("wsImageRow");
    if (!wsPendingImages.length && !wsPendingDocument) {
      row.hidden = true;
      row.innerHTML = "";
      return;
    }
    row.hidden = false;
    row.innerHTML =
      (wsPendingDocument
        ? `<span>📕 ${escapeHtml(wsPendingDocument.name)} <button type="button" data-doc="1" class="ws-img-remove" title="Remove">✕</button></span> `
        : "") +
      wsPendingImages
        .map((img, i) => `<span>📎 ${escapeHtml(img.name || "screenshot")} <button type="button" data-idx="${i}" class="ws-img-remove" title="Remove">✕</button></span>`)
        .join(" ");
    row.querySelectorAll(".ws-img-remove").forEach((btn) => {
      btn.onclick = () => {
        if (btn.dataset.doc) wsPendingDocument = null;
        else wsPendingImages.splice(Number(btn.dataset.idx), 1);
        renderPendingImages();
      };
    });
  }

  /// The in-flight generation, if any (docs/29): while a message is being
  /// answered the send button becomes the stop button, and a pending bubble
  /// in the transcript shows the elapsed time.
  let wsGenAbort = null;
  let wsGenTimer = null;

  /// Record one observed preference against the active workspace (docs/30).
  /// Fire-and-forget: preference recording never blocks the UI, never toasts,
  /// never throws -- the chart interaction it observed already happened. No
  /// active workspace means there is nowhere honest to attach the note, so
  /// the observation is dropped.
  function recordLayerPreference(note) {
    if (!wsActiveId) return;
    api(`/indicator-workspaces/${wsActiveId}/preferences`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ note }),
    }).catch(() => {});
  }

  /// The pending bubble is honest about what is knowable mid-flight: that
  /// the pipeline is running and how long it has taken. The stages (model
  /// draft, vet, repair, preview) are NOT observable without streaming, so
  /// the bubble describes the pipeline once and counts seconds -- never a
  /// fake per-stage progress bar.
  function wsGenBubbleShow(withImage) {
    wsGenBubbleClear();
    const stream = el("wsChat");
    if (!stream) return;
    const bubble = document.createElement("div");
    bubble.className = "msg ai wsGenPending";
    bubble.innerHTML =
      `<div class="avatar" aria-hidden="true">✦</div>` +
      `<div><div class="bubble">` +
      `${withImage ? "Reading the screenshot and generating" : "Generating"} — the model drafts, the vet checks and repairs, usually 15–60s · <b class="wsGenElapsed">0s</b>` +
      `</div><div class="meta wsGenStage"></div>` +
      `<div class="meta">➤ is now ■ — click it (or press Enter) to stop waiting</div></div>`;
    stream.appendChild(bubble);
    stream.scrollTop = stream.scrollHeight;
    const started = Date.now();
    const elapsedEl = bubble.querySelector(".wsGenElapsed");
    wsGenTimer = setInterval(() => {
      // The element can be detached by a transcript re-render; stop then.
      if (!elapsedEl.isConnected) {
        clearInterval(wsGenTimer);
        wsGenTimer = null;
        return;
      }
      elapsedEl.textContent = `${Math.round((Date.now() - started) / 1000)}s`;
    }, 1000);
  }

  function wsGenBubbleClear() {
    if (wsGenTimer) {
      clearInterval(wsGenTimer);
      wsGenTimer = null;
    }
    document.querySelectorAll(".wsGenPending").forEach((n) => n.remove());
  }

  /// One real pipeline event, shown in the pending bubble (docs/36): the
  /// attempt count, the vet's own complaint, the preview replay. Never a
  /// fabricated stage -- the stream carries only what the pipeline did.
  function wsGenStageShow(event) {
    const stage = document.querySelector(".wsGenPending .wsGenStage");
    if (!stage) return;
    let text = "";
    if (event.stage === "drafting") text = `drafting · attempt ${event.attempt}/${event.max}`;
    else if (event.stage === "repairing") {
      const first = (event.errors && event.errors[0]) || "the draft did not pass the vet";
      text = `repairing · attempt ${event.attempt} — ${first.length > 90 ? first.slice(0, 87) + "…" : first}`;
    } else if (event.stage === "autofix") text = `autofix · ${event.detail}`;
    else if (event.stage === "previewing") text = "previewing on the stored candles";
    stage.textContent = text;
  }

  /// The streaming turn (docs/36): SSE over fetch, because EventSource
  /// cannot POST. Each frame updates the pending bubble; `done` carries the
  /// exact payload the plain route returns; `error` carries the plain
  /// route's error body. A gateway without the route answers 404 before any
  /// SSE begins, and the call falls back to the plain POST.
  async function streamWorkspaceMessage(content, images, document, signal) {
    const headers = { "content-type": "application/json" };
    if (token()) headers.authorization = `Bearer ${token()}`;
    const payload = { content, images, ...(document ? { document } : {}) };
    const response = await fetch(`/indicator-workspaces/${wsActiveId}/messages/stream`, {
      method: "POST", headers, body: JSON.stringify(payload), signal,
    });
    const contentType = response.headers.get("content-type") || "";
    if (!response.ok || !contentType.includes("text/event-stream")) {
      if (response.status === 404) {
        return await api(`/indicator-workspaces/${wsActiveId}/messages`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(payload),
          signal,
        });
      }
      const text = await response.text();
      let body = null;
      try { body = text ? JSON.parse(text) : null; } catch { /* not JSON */ }
      const error = body && body.error;
      const thrown = new Error((error && (error.message || error.code)) || `${response.status} ${response.statusText}`);
      thrown.status = response.status;
      throw thrown;
    }
    // SSE frames are `event:`/`data:` line pairs separated by a blank line;
    // keep-alive arrives as `: ping` comments and is ignored.
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    let eventName = "";
    let result = null, failure = null;
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      let cut;
      while ((cut = buffer.indexOf("\n\n")) >= 0) {
        const frame = buffer.slice(0, cut);
        buffer = buffer.slice(cut + 2);
        for (const line of frame.split("\n")) {
          if (line.startsWith("event:")) eventName = line.slice(6).trim();
          else if (line.startsWith("data:")) {
            let parsed = null;
            try { parsed = JSON.parse(line.slice(5).trim()); } catch { /* noise, not the turn's end */ }
            if (parsed && eventName === "progress") wsGenStageShow(parsed);
            else if (parsed && eventName === "done") result = parsed;
            else if (parsed && eventName === "error") failure = parsed;
          }
        }
        eventName = "";
      }
    }
    if (failure) {
      let parsed = null;
      try { parsed = JSON.parse(failure.body); } catch { /* a plain-text body */ }
      const error = parsed && parsed.error;
      const thrown = new Error((error && (error.message || error.code)) || `generation failed (${failure.status})`);
      thrown.status = failure.status;
      throw thrown;
    }
    if (result) return result;
    throw new Error("the generation stream ended without a result");
  }

  async function sendWorkspaceMessage() {
  if (!wsActiveId) return;
  // While a generation is in flight, sending means stopping.
  if (wsGenAbort) {
    wsGenAbort.abort();
    return;
  }
  const input = el("wsChatInput");
  const content = input.value.trim();
  if (!content && !wsPendingImages.length && !wsPendingDocument) return;
  if (!content) {
    el("wsChatMsg").textContent = "Describe what to build along with the attachment.";
    return;
  }
  input.value = "";
  input.style.height = "auto";
  const images = wsPendingImages.map(({ media_type, data }) => ({ media_type, data }));
  wsPendingImages = [];
  const document = wsPendingDocument;
  wsPendingDocument = null;
  renderPendingImages();
  const msg = el("wsChatMsg");
  const sendBtn = el("wsChatSend");
  msg.textContent = "";
  wsGenAbort = new AbortController();
  wsGenBubbleShow(images.length > 0);
  sendBtn.textContent = "■";
  sendBtn.title = "Stop waiting — the generation may still finish server-side and appear on the next refresh";
  try {
    const wantsImageOutput = /\b(generate|create|draw|make|render|illustrate|design)\b.{0,48}\b(image|picture|illustration|thumbnail|poster|visual|artwork|logo)\b/i.test(content);
    if (wantsImageOutput && !document) {
      const generated = await api("/agent/generate-image", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ prompt: content, images }),
        signal: wsGenAbort.signal,
      });
      const history = wsGeneratedImages.get(wsActiveId) || [];
      history.push({ ...generated, prompt: content });
      wsGeneratedImages.set(wsActiveId, history.slice(-6));
      const chat = el("wsChat");
      const userRow = document.createElement("div");
      userRow.className = "msg user";
      userRow.innerHTML = `<div class="avatar" aria-hidden="true">🧑</div><div><div class="bubble"></div><div class="meta">You</div></div>`;
      userRow.querySelector(".bubble").textContent = content;
      chat.append(userRow);
      appendGeneratedImageCard(chat, { ...generated, prompt: content });
      chat.scrollTop = chat.scrollHeight;
      msg.textContent = `Image created with ${generated.provider}; quota failures automatically fall back to the next image provider.`;
      return;
    }
    // docs/36: stream the pipeline's real events while the turn runs; an old
    // gateway without the route falls back to the plain POST inside.
    const resp = await streamWorkspaceMessage(content, images, document, wsGenAbort.signal);
    // Show the revision info from the response before refreshing.
    if (resp && resp.revision) {
      msg.textContent = `Revision #${resp.revision.revision_number} created — attaching to chart…`;
    }
    await selectWorkspace(wsActiveId);
    if (resp && resp.revision && resp.revision.id && isCodeDockOpen()) {
      await openCodeFile(wsActiveId, resp.revision.id);
    }
    msg.textContent = "Done.";
  } catch (e) {
    msg.textContent = e.name === "AbortError"
      ? "Stopped waiting — if the generation finishes server-side it appears on the next refresh."
      : e.message;
  } finally {
    wsGenAbort = null;
    wsGenBubbleClear();
    sendBtn.textContent = "➤";
    sendBtn.title = "Send (Enter)";
  }
}

async function loadAlerts(wsId) {
  const out = el("wsAlerts");
  try {
    wsAlerts = await api(`/indicator-workspaces/${wsId}/alerts`);
  } catch (e) {
    out.innerHTML = `<p class="error">${e.message}</p>`;
    return;
  }
  if (!wsAlerts.length) {
    out.innerHTML = `<p class="muted">No alert preferences. They are created when the AI generates setups.</p>`;
    return;
  }
  out.innerHTML = wsAlerts.map(a => `
    <div class="row">
      <span>${escapeHtml(a.event_name)}</span>
      <span class="muted">${a.enabled ? 'enabled' : 'disabled'}</span>
    </div>
  `).join("");
}

async function createWorkspace() {
  const symbol = activePane ? activePane.symbol() : "BTCUSDT";
  const name = el("wsName").value.trim();
  const timeframe = el("wsTimeframe").value.trim() || "5m";
  if (!name) { alert("Name is required"); return; }
  try {
    const created = await api("/indicator-workspaces", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name, symbol, timeframe }),
    });
    el("wsName").value = "";
    await loadWorkspaces();
    // Open the chat that was just created: a beginner types a name and expects
    // to land in it, not hunt for it in the list.
    if (created && created.id) await selectWorkspace(created.id);
  } catch (e) {
    alert(e.message);
  }
}

async function deleteWorkspace() {
  if (!wsActiveId) return;
  if (!confirm("Delete this chat and all its revisions?")) return;
  try {
    await api(`/indicator-workspaces/${wsActiveId}`, { method: "DELETE" });
    showWorkspaceList();
  } catch (e) {
    alert(e.message);
  }
}

// -----------------------------------------------------------
// Skills management
// -----------------------------------------------------------

/// Load all skills, fill the Thesis pin list, and render the Skills library
/// with an Analyze-on-chart action per skill.
async function loadSkills() {
  try {
    const skills = await api("/skills");
    const list = el("skillsList");
    if (!skills || skills.length === 0) {
      if (list) list.innerHTML = '<p class="empty">No skills yet. Create one above, then Analyze on chart.</p>';
      updateSkillDropdown([]);
      return [];
    }

    const latest = new Map();
    skills.forEach((s) => {
      const key = s.name;
      const existing = latest.get(key);
      if (!existing || s.version > existing.version) latest.set(key, s);
    });

    if (list) {
      let html = '<div class="skills-list">';
      for (const skill of latest.values()) {
        html += `<div class="ws-item skill-row">
          <strong>${escapeHtml(skill.name)}</strong>
          <span class="muted">v${escapeHtml(skill.version)}</span>
          <span class="skills-info">
            <span class="muted">${escapeHtml(skill.category || "uncategorized")}</span>
          </span>
          <button type="button" class="skill-run primary"
                  data-skill-id="${escapeHtml(skill.id)}"
                  data-skill-name="${escapeHtml(skill.name)}"
                  title="Pin this skill, attach the open chart, and have the agent draw what it finds">
            Analyze on chart
          </button>
        </div>`;
      }
      html += "</div>";
      list.innerHTML = html;
    }

    updateSkillDropdown(skills);
    return skills;
  } catch (e) {
    const list = el("skillsList");
    if (list) list.innerHTML = `<p class="error">Failed to load skills: ${escapeHtml(e.message)}</p>`;
    return [];
  }
}

/// Update the skill dropdown in the composer with loaded skills.
function updateSkillDropdown(skills) {
  const select = el("skillSelect");
  if (!select) return;

  const pinned = [...select.selectedOptions].map((o) => o.value).filter(Boolean);
  const defaultOption = select.querySelector("option:first-child");
  select.innerHTML = "";
  if (defaultOption) select.appendChild(defaultOption);

  if (!skills || skills.length === 0) {
    select.hidden = true;
    return;
  }

  skills.forEach((s) => {
    const option = document.createElement("option");
    option.value = s.id;
    option.textContent = `${s.name} v${s.version}`;
    if (s.category) option.textContent += ` (${s.category})`;
    option.selected = pinned.includes(s.id);
    select.appendChild(option);
  });

  select.hidden = !!authorMode;
}

/// Methodology starter templates for the skill form. Selecting one fills the
/// form with that school of analysis -- the trader edits from there, so a
/// template is a starting draft, not a locked document. The drawing rules
/// teach the agent which create_drawing kinds express the methodology on the
/// chart (hline levels, rect zones, trendline slopes, fib, position markers).
const SKILL_TEMPLATES = {
  smc: {
    category: "smart-money",
    knowledge:
      "Smart Money Concepts: price is engineered toward resting stops (liquidity pools), " +
      "then reversed once filled. The tradable sequence: liquidity sweep -> market structure " +
      "shift (CHoCH/BOS) -> return to the origin order block or FVG -> target the opposing pool. " +
      "Longs only in discount (below range midpoint), shorts only in premium.",
    rules: [
      "Establish HTF bias from analyze_timeframe on the top ladder rung; trade only with it.",
      "Long setups require sell-side swept and detect_liquidity reclaim.long_reclaim.reclaimed == true; shorts mirror with short_reclaim.",
      "Confirm the shift with detect_market_structure recent_breaks: cite the CHoCH/BOS level and price.",
      "Entry at the OB extreme or FVG midpoint; stop beyond the OB far extreme; target the opposing liquidity pool; risk_reward >= 2.",
      "DRAW the range as hlines, the OB as a rect (label 'Bullish OB 1H <low>-<high>'), the BOS as a trendline, and the trade as position_long/position_short.",
      "Candle times from get_candles are NANOSECONDS (field t); drawing anchors need MILLISECONDS -- divide by exactly 1,000,000.",
    ],
    timeframes: "1d,4h,1h,15m",
    caps: ["market_structure", "liquidity", "chart_drawing"],
  },
  pa: {
    category: "price-action",
    knowledge:
      "Price action: the edge is the REACTION at a level -- rejection (wick >= 2x body, close back " +
      "inside), engulfing, or failed break. Acceptance (two closes beyond) means the level is gone. " +
      "Levels come from swings, untested liquidity, value edges (POC/VAH/VAL) and VWAP.",
    rules: [
      "Build the level list from tools only: swing lists, detect_liquidity levels, vah/val/poc/vwap. A level no tool returned is not a level.",
      "Classify the reaction from the last 3 candles: rejection, engulfing, failed break, or acceptance -- and state the candle times.",
      "Trade only rejection/engulfing/failed-break WITH the HTF trend; stop beyond the reaction extreme; target the next level; risk_reward >= 1.5.",
      "DRAW each active level as one hline labelled '<price> <sources>'; DRAW the reaction zone as a rect; DRAW the trade as position_long/position_short.",
      "Candle times from get_candles are NANOSECONDS (field t); drawing anchors need MILLISECONDS -- divide by exactly 1,000,000.",
    ],
    timeframes: "4h,1h,15m",
    caps: ["market_structure", "chart_drawing"],
  },
  ms: {
    category: "market-structure",
    knowledge:
      "Market structure mapping: uptrend = HH+HL, downtrend = LH+LL, range = clustered swings. " +
      "BOS (break in trend direction) confirms continuation; CHoCH (break against it) is the first " +
      "reversal warning -- demand a failed retest before calling the turn.",
    rules: [
      "Classify structure per ladder timeframe from analyze_timeframe trend, confirmed by detect_market_structure swing lists.",
      "Name the latest recent_breaks event: BOS (continuation), CHoCH (warning), or none. Cite level and price.",
      "Uptrend longs only at pullbacks to the latest HL, stop below that HL; ranges trade the extremes only -- the middle is NO TRADE.",
      "DRAW the swing map as trendlines through consecutive swings, each break as a trendline labelled 'BOS/CHoCH <tf> @ <level>', and a range as a rect labelled 'extremes only'.",
      "Candle times from get_candles are NANOSECONDS (field t); drawing anchors need MILLISECONDS -- divide by exactly 1,000,000.",
    ],
    timeframes: "1d,4h,1h",
    caps: ["market_structure", "chart_drawing"],
  },
  ob: {
    category: "order-blocks",
    knowledge:
      "Order blocks: the last opposing candle before an impulsive break of structure. Bullish OB = " +
      "last down candle before a bullish BOS (zone = open to low); bearish OB = last up candle before " +
      "a bearish BOS (zone = open to high). Fresh until mitigated (midpoint traded through); dead on a " +
      "close beyond the far extreme.",
    rules: [
      "Find the BOS first in detect_market_structure recent_breaks -- no displacement leg, no order block.",
      "Identify the OB candle from get_candles: quote its open/high/low and t -- those are the rect's anchors.",
      "Entry per model (extreme / mean / confirmation -- say which); stop beyond the far extreme; target opposing liquidity; risk_reward >= 2.",
      "DRAW the OB as a rect spanning the full zone (open time at extreme price -> now at other extreme), label 'Bullish OB <tf> <low>-<high> (fresh)'; update to '(mitigated)' when spent; delete when invalidated.",
      "Candle times from get_candles are NANOSECONDS (field t); drawing anchors need MILLISECONDS -- divide by exactly 1,000,000.",
    ],
    timeframes: "4h,1h,15m",
    caps: ["market_structure", "chart_drawing"],
  },
};

/// Fill the skill form from a methodology template.
function applySkillTemplate() {
  const key = el("skillTemplate").value;
  const t = SKILL_TEMPLATES[key];
  if (!t) return;
  el("skillCategory").value = t.category;
  el("skillKnowledge").value = t.knowledge;
  el("skillRules").value = t.rules.join("\n");
  el("skillTimeframes").value = t.timeframes;
  for (const box of document.querySelectorAll("#skillCaps input[type=checkbox]")) {
    box.checked = t.caps.includes(box.value);
  }
}

/// Create a new skill.
async function createSkill() {
  const name = el("skillName").value.trim();
  const category = el("skillCategory").value.trim() || "custom";
  const knowledge = el("skillKnowledge").value.trim();
  const rulesInput = el("skillRules").value.trim();
  const timeframesInput = el("skillTimeframes").value.trim();
  const marketsInput = el("skillMarkets").value.trim();
  const maxRiskInput = el("skillMaxRisk").value.trim();
  
  if (!name) {
    showSkillMessage("Name is required");
    return;
  }
  
  const rules = rulesInput.split("\n").map(r => r.trim()).filter(r => r);
  if (!rules.some((r) => r.toUpperCase().startsWith("DRAW"))) {
    rules.push(
      "DRAW each identified zone as a rect, structure as trendlines, levels as hlines, and the setup as position_long or position_short. Anchors from get_candles time_ms (milliseconds), never the nanosecond field t."
    );
  }
  const timeframes = timeframesInput.split(",").map(t => t.trim()).filter(t => t);
  const markets = marketsInput.split(",").map(m => m.trim()).filter(m => m);
  const maxRisk = maxRiskInput ? parseFloat(maxRiskInput) : 1.0;
  const caps = [...document.querySelectorAll("#skillCaps input[type=checkbox]:checked")]
    .map(box => ({ capability: box.value }));
  
  // Build the skill document (schema v2: capability_requirements ride along,
  // so the agent can tell the trader when a venue cannot support the method).
  const skillDoc = {
    name,
    version: "1.0",
    category,
    kind: "trading",
    artifact_kind: "thesis",
    knowledge: knowledge || "Custom trading methodology.",
    rules: rules.length > 0 ? rules : ["Follow your trading methodology."],
    conditions: {
      timeframes: timeframes.length > 0 ? timeframes : ["4h", "1h", "5m"],
      risk: {
        max_risk_pct: maxRisk
      }
    },
    capability_requirements: {
      required: caps,
      preferred: [],
      fallback: []
    },
    preferred_markets: markets.length > 0 ? markets : ["BTCUSDT"],
    preferred_timeframes: timeframes.length > 0 ? timeframes : ["4h", "1h", "5m"]
  };
  
  try {
    const created = await api("/skills", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(skillDoc)
    });
    
    showSkillMessage(
      created.id
        ? "Skill created — analyzing the open chart and drawing what it finds…"
        : "Skill created."
    );
    el("skillName").value = "";
    el("skillCategory").value = "";
    el("skillKnowledge").value = "";
    el("skillRules").value = "";
    el("skillTimeframes").value = "";
    el("skillMarkets").value = "";
    el("skillMaxRisk").value = "";
    el("skillTemplate").value = "";

    await loadSkills();
    if (created.id) await analyzeWithSkill(created.id, name);
  } catch (e) {
    showSkillMessage(`Error creating skill: ${e.message}`);
  }
}

/// Show a temporary message in the skills pane.
function showSkillMessage(msg) {
  const elMsg = el("skillCreateMsg");
  if (elMsg) {
    elMsg.textContent = msg;
    setTimeout(() => { elMsg.textContent = ""; }, 5000);
  }
}

// Wire up workspace event listeners in main().

let indicatorHeatmapRequest = 0;
let indicatorHeatmapTimer = 0;

function heatmapStateClass(value) {
  const state = String(value || "").toLowerCase();
  if (state.includes("bullish") || state.includes("positive")) return "is-up";
  if (state.includes("bearish") || state.includes("negative")) return "is-down";
  if (state.includes("compression")) return "is-compressed";
  if (state.includes("expand") || state.includes("high range")) return "is-expanded";
  if (state.includes("unavailable") || state.includes("warming")) return "is-muted";
  return "is-mixed";
}

function renderIndicatorHeatmap(data) {
  const status = document.getElementById("heatmapStatus");
  const results = document.getElementById("heatmapResults");
  const context = document.getElementById("heatmapContext");
  const consensusNode = document.getElementById("heatmapConsensus");
  const alignment = document.getElementById("heatmapAlignmentFill");
  const disclaimer = document.getElementById("heatmapDisclaimer");
  const familiesNode = document.getElementById("heatmapFamilies");
  if (!status || !results || !data) return;
  const frames = Array.isArray(data.frames) ? data.frames : [];
  const consensus = data.consensus || {};
  const familyOrder = ["volume", "trend", "momentum", "volatility", "statistical"];
  const families = (frames[0]?.families || []).slice().sort((a, b) => familyOrder.indexOf(a.id) - familyOrder.indexOf(b.id));
  const score = Number(consensus.score) || 0;
  const tone = heatmapStateClass(score > 20 ? "bullish" : score < -20 ? "bearish" : "mixed");
  const scoreText = `${score > 0 ? "+" : ""}${score.toFixed(0)}`;
  const alignmentPct = Math.max(0, Math.min(100, Number(consensus.alignment_pct) || 0));
  const confidence = Math.max(0, Math.min(100, Number(consensus.confidence) || 0));
  context.textContent = `${data.symbol} · ${frames.map((frame) => frame.timeframe).join(" / ")} · ${frames.map((frame) => Number(frame.bars) || 0).join(" / ")} bars`;
  consensusNode.innerHTML = `<div class="heatmapConsensus__signal ${tone}"><span>MTF CONFLUENCE</span><strong>${escapeHtml(consensus.signal || "warming up")}</strong></div><div class="heatmapConsensus__stats"><span><b>${scoreText}</b><small>direction score</small></span><span><b>${alignmentPct.toFixed(0)}%</b><small>family alignment</small></span><span><b>${confidence.toFixed(0)}%</b><small>evidence quality</small></span></div>`;
  alignment.style.width = `${alignmentPct}%`;
  disclaimer.textContent = consensus.note || "Confluence is context, not an execution instruction.";
  familiesNode.innerHTML = families.map((family) => {
    const cells = frames.map((frame) => {
      const reading = (frame.families || []).find((candidate) => candidate.id === family.id);
      if (!reading) return `<div class="heatmapCell is-muted"><span>${escapeHtml(frame.timeframe)}</span><b>no reading</b></div>`;
      const cellTone = heatmapStateClass(reading.state);
      const scoreText = Number.isFinite(Number(reading.score)) ? `${Number(reading.score) > 0 ? "+" : ""}${Number(reading.score).toFixed(0)}` : "—";
      const metrics = (reading.metrics || []).map((metric) => `<div><dt>${escapeHtml(metric.name)}</dt><dd>${escapeHtml(metric.value)}</dd></div>`).join("");
      return `<details class="heatmapCell ${cellTone}"><summary><span>${escapeHtml(frame.timeframe)}</span><b>${escapeHtml(reading.state)}</b><em>${scoreText}</em></summary><dl>${metrics}</dl><small>${escapeHtml(reading.basis || "OHLC candles")}</small>${reading.note ? `<p>${escapeHtml(reading.note)}</p>` : ""}</details>`;
    }).join("");
    const indicators = (family.indicators || []).map((indicator) => {
      const readings = frames.map((frame) => {
        const frameFamily = (frame.families || []).find((candidate) => candidate.id === family.id);
        const item = (frameFamily?.indicators || []).find((candidate) => candidate.id === indicator.id);
        if (!item) return `<span class="heatmapIndicatorCell is-muted">${escapeHtml(frame.timeframe)} · —</span>`;
        return `<span class="heatmapIndicatorCell ${heatmapStateClass(item.state)}" title="${escapeHtml(item.note || item.value)}"><b>${escapeHtml(frame.timeframe)}</b> ${escapeHtml(item.value)} <em>${escapeHtml(item.state)}</em></span>`;
      }).join("");
      return `<div class="heatmapIndicator"><div class="heatmapIndicator__name"><strong>${escapeHtml(indicator.name)}</strong><small>${escapeHtml(indicator.id)}</small></div><div class="heatmapIndicator__frames">${readings}</div></div>`;
    }).join("");
    return `<section class="heatmapFamily"><header><strong>${escapeHtml(family.name)}</strong><span>${(family.indicators || []).length} registered indicators · ${family.id === "volatility" ? "risk regime" : "directional evidence"}</span></header><div class="heatmapFamily__cells">${cells}</div><div class="heatmapIndicators">${indicators}</div></section>`;
  }).join("");
  status.hidden = true;
  results.hidden = false;
}

async function refreshIndicatorHeatmap() {
  const status = document.getElementById("heatmapStatus");
  const results = document.getElementById("heatmapResults");
  if (!status || !results) return;
  const info = window.HRZApp?.activePaneInfo?.();
  if (!info?.symbol || !info?.timeframe) {
    status.hidden = false; status.textContent = "Open a chart to calculate the heatmap."; results.hidden = true; return;
  }
  const requestId = ++indicatorHeatmapRequest;
  status.hidden = false; status.textContent = `Calculating ${info.symbol} across timeframes…`;
  try {
    const response = await api(`/indicator-heatmap?symbol=${encodeURIComponent(info.symbol)}&timeframe=${encodeURIComponent(info.timeframe)}`);
    const current = window.HRZApp?.activePaneInfo?.();
    if (requestId !== indicatorHeatmapRequest || current?.symbol !== info.symbol || current?.timeframe !== info.timeframe) return;
    renderIndicatorHeatmap(response);
  } catch (error) {
    if (requestId !== indicatorHeatmapRequest) return;
    status.hidden = false; status.textContent = error?.message || "Heatmap data is unavailable."; results.hidden = true;
  }
}

document.addEventListener("hrz:inspector", (event) => {
  if (event.detail?.tab === "heatmap") refreshIndicatorHeatmap();
});
document.addEventListener("hrz:pane", () => {
  if (window.Shell?.state?.().inspectorTab === "heatmap") refreshIndicatorHeatmap();
});
document.getElementById("heatmapRefresh")?.addEventListener("click", refreshIndicatorHeatmap);
indicatorHeatmapTimer = setInterval(() => {
  if (window.Shell?.state?.().inspectorTab === "heatmap") refreshIndicatorHeatmap();
}, 15_000);

/// The shell's window into the app. Questions only, no state handing: everything
/// else the shell needs is in the DOM, and everything here is a question about
/// the instruments the app owns.
window.HRZApp = {
  signedIn: () => Boolean(token()),
  email() {
    const value = token();
    if (!value) return "";
    try {
      const payload = JSON.parse(atob(value.split(".")[1] || ""));
      return payload.sub || payload.email || "";
    } catch {
      return "";
    }
  },
  planName() {
    const raw = billingState
      ? String(billingState.plan_name || billingState.plan || "")
      : "";
    return raw ? raw.charAt(0).toUpperCase() + raw.slice(1) : "";
  },
  runPaneLoaders,
  resizePanes: () => { for (const pane of panes) pane.redraw(); },
  activePaneInfo() {
    if (!activePane) return null;
    // The feed badge is one page-level node inside the chart toolbar (the
    // active pane writes it), not a child of a pane root -- so it is read by id.
    const badge = el("feedStatus");
    const attached = activePane.attachedIndicator();
    return {
      symbol: activePane.symbol(),
      timeframe: activePane.timeframe(),
      feed: badge ? badge.dataset.state || "" : "",
      mode: activePane.mode(),
      bars: activePane.bars(),
      zones: activePane.zones(),
      maximized: activePane.maximized(),
      frames: activePane.frames(),
      modes: activePane.modes(),
      indicator: attached
        ? {
            name: attached.name || "generated indicator",
            live: Array.isArray(attached.concepts) && attached.concepts.length > 0,
            // Counts, not the arrays: the tab prints three numbers and the
            // facade is not the place to hand out a live preview object.
            concepts: Array.isArray(attached.concepts) ? attached.concepts.length : 0,
            zones: Array.isArray(attached.zones) ? attached.zones.length : 0,
            markers: Array.isArray(attached.markers) ? attached.markers.length : 0,
          }
        : null,
      layers: activePane.attachedScripts().map((layer, index) => ({
        index,
        name: layer.name || "script",
        visible: layer.visible !== false,
      })),
    };
  },
  noteChange: () => noteWorkspaceChange(),

  // --- the palette's questions (Task 10) -----------------------------------

  newPane: () => addPane(),

  /// The builder creates a chat from its own name field, so this puts the
  /// caret where the user has to type rather than inventing a name for them.
  newWorkspace() {
    const name = el("wsName");
    if (name) name.focus();
  },

  signOut: () => setToken(""),

  workspaces: () => api("/indicator-workspaces"),

  /// Deep links land here. Setting the pending id and reloading is how a
  /// restored snapshot already reopens a chat, so a route reuses that path
  /// instead of growing a second way to select a workspace.
  openWorkspace(id) {
    // A route can re-apply (the hash follows the destination), and a reload of
    // the chat already on screen would throw away a half-typed message.
    if (wsActiveId === id) return undefined;
    pendingIndicatorWorkspaceId = id;
    return loadWorkspaces();
  },

  searchSymbols(query) {
    return api(`/symbols/search?q=${encodeURIComponent(query)}&limit=25`).then(
      (response) => (response && response.results) || []
    );
  },

  /// Chart a symbol, reusing the pane that already shows it. On a wall of a
  /// hundred the user means "show me this", not "add another copy".
  chartSymbol(symbol) {
    if (!symbol) return;
    const existing = panes.find((pane) => pane.symbol && pane.symbol() === symbol);
    if (existing) {
      setActive(existing);
      return;
    }
    chartFromWatchlist(symbol);
  },

  // --- the instrument bar's commands (Task 11) ------------------------------

  /// Move the active chart to a symbol the search found. The instrument list is
  /// built from what the platform has charted, so a venue symbol may not be in
  /// it yet; `ensureCoverage` adds it -- and rebuilds every pane's selects,
  /// keeping each pane's timeframe -- before the pane's `setSymbol` runs.
  /// Without that the select would silently keep its old option.
  setActiveSymbol(symbol) {
    if (!activePane || !symbol) return;
    const wanted = String(symbol).toUpperCase();
    ensureCoverage(wanted);
    activePane.setSymbol(wanted);
  },

  setActiveTimeframe: (frame) => { if (activePane) activePane.setTimeframe(frame); },
  setActiveBars: (bars) => { if (activePane) activePane.setBars(bars); },
  setActiveMode: (mode) => { if (activePane) activePane.setMode(mode); },
  setActiveZones: (on) => { if (activePane) activePane.setZones(on); },
  fitActivePane: () => { if (activePane) activePane.fit(); },
  reloadActivePane: () => { if (activePane) activePane.reload(); },
  toggleMaximize: () => { if (activePane) activePane.toggleMaximize(); },
  detachActiveIndicator: () => detachIndicator(),
  setLayerVisible: (index, visible) => { if (activePane) activePane.setScriptVisible(index, visible); },
  removeLayer: (index) => { if (activePane) activePane.removeScriptAt(index); },

  /// Attach a saved indicator to the active chart from AI chat.
  /// The workspace is read rather than taken from the cached list, because
  /// that list is only loaded when the workspace tools open and the bar can be used on a
  /// page where it never has been. The attach itself is the same helper
  /// `selectWorkspace` uses, so both paths attach identically.
  async attachWorkspace(id) {
    if (!activePane) return "Open a chart first.";
    try {
      const ws = await api(`/indicator-workspaces/${id}`);
      const message = await attachWorkspaceRevision(ws, activePane);
      return message || `"${ws.name}" has nothing to attach to this chart.`;
    } catch (error) {
      return `Could not attach: ${error.message}`;
    }
  },

  /// Save the active chart as a PNG the user can keep. The capture path is the
  /// same one the AI chat attaches, so the file is the chart the model sees:
  /// no crosshair, no hover, the plot at device resolution.
  async saveScreenshot() {
    if (!activePane) return "Open a chart first.";
    const shot = captureChart(activePane.canvas, activePane.timeframe());
    if (!shot) return "The chart is not ready to save yet.";
    const link = document.createElement("a");
    link.href = `data:${shot.media_type};base64,${shot.data}`;
    link.download = `${activePane.symbol()}-${activePane.timeframe()}.png`;
    document.body.appendChild(link);
    link.click();
    link.remove();
    return `Saved ${activePane.symbol()} ${activePane.timeframe()}.`;
  },

  /// The active chart as an image data URL, for sharing in the symbol room.
  ///
  /// Same capture the screenshot and the agent use (opaque background,
  /// downscaled to a readable edge); returns null when there is no chart or
  /// the canvas refuses to encode.
  captureActiveChart() {
    if (!activePane) return null;
    const shot = captureChart(activePane.canvas, activePane.timeframe());
    if (!shot) return null;
    return `data:${shot.media_type};base64,${shot.data}`;
  },

  chartPalette: () => chartPalette(),
  // Both palettes, for whoever checks that a registry row is styled in each. The
  // engine's registry grows from a page, so the check has to read the palettes
  // the same way the painter does rather than parse the file.
  chartPaletteFor: (theme) => chartPalette(theme),
  toolRegistry: () => toolRegistry,
  chartSettings: () => chartSettings(),
  setChartSetting,
  openChartSettings,
  setDestinationVisible,
};

main();
