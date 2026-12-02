// Small UI affordances for the production workstation layer.
// Nothing here computes market data. It only wires presentation helpers.
(function () {
  "use strict";

  document.addEventListener("click", (event) => {
    const chip = event.target.closest("[data-chat-suggest]");
    if (chip) {
      const input = document.getElementById("chatInput");
      const send = document.getElementById("chatSend");
      if (input && send) {
        input.value = chip.dataset.chatSuggest || "";
        input.focus();
        send.click();
        document.querySelectorAll(".chatSuggest").forEach((node) => node.classList.add("chatSuggest--hidden"));
      }
      return;
    }

    const send = event.target.closest("#chatSend");
    if (send) {
      document.querySelectorAll(".chatSuggest").forEach((node) => node.classList.add("chatSuggest--hidden"));
    }
  });

  const timeframe = document.getElementById("wsTimeframe");
  const context = document.getElementById("wsContextTf");
  if (timeframe && context) {
    const sync = () => { context.textContent = timeframe.value; };
    timeframe.addEventListener("change", sync);
    sync();
  }

  // A desktop session restored into a phone would arrive with both bottom
  // sheets open and no chart visible. Close them once on a compact load, and
  // again only when a window actually crosses down from the desktop layout;
  // deliberately opening a sheet afterwards stays the user's choice.
  const compactNow = () => Boolean(window.matchMedia && window.matchMedia("(max-width: 1023px)").matches);
  const closeSheets = () => {
    if (!window.Shell) return;
    const state = window.Shell.state();
    if (state.destination !== "charts") return;
    if (state.inspectorOpen) window.Shell.setInspectorOpen(false);
    if (!state.watchlistCollapsed) window.Shell.setWatchlistCollapsed(true);
    // The bottom dock is the third sheet. A saved session that restores it on
    // a phone leaves roughly a third of the screen for the chart it is docked
    // under, so it starts closed there too.
    if (state.dockOpen && window.Shell.closeDock) window.Shell.closeDock();
  };
  let compact = compactNow();
  // The load-time pass can run before the shell has restored its route, so the
  // destination still reads "dashboard" and the guard below skips it. Retry a
  // few times over the first two seconds; each pass is a no-op once the sheets
  // are already shut.
  if (compact) {
    closeSheets();
    [250, 800, 1600].forEach((delay) => window.setTimeout(() => {
      if (compactNow()) closeSheets();
    }, delay));
  }
  window.addEventListener("resize", () => {
    const next = compactNow();
    if (next && !compact) closeSheets();
    compact = next;
  });
  // Arriving at the charts destination on a phone is the other moment the
  // sheets need to be shut.
  window.addEventListener("hashchange", () => {
    if (compactNow()) closeSheets();
  });

  // The left drawing rail is scrollable, so its hover tooltip cannot be a child
  // of the rail (overflow clips it). This host floats above everything and is
  // positioned from the hovered button's bounding rect.
  const tooltip = document.getElementById("globalTooltip");
  if (tooltip) {
    const rail = document.getElementById("globalTools");
    const show = (button) => {
      const text = button.getAttribute("aria-label") || button.title;
      if (!text) return;
      tooltip.textContent = text;
      tooltip.classList.add("visible");
      const r = button.getBoundingClientRect();
      const w = tooltip.offsetWidth;
      const h = tooltip.offsetHeight;
      const left = r.right + 10;
      const top = r.top + r.height / 2;
      // Clamp to viewport
      tooltip.style.left = `${Math.min(left, window.innerWidth - w - 8)}px`;
      tooltip.style.top = `${Math.max(8, Math.min(top - h / 2, window.innerHeight - h - 8))}px`;
    };
    const hide = () => tooltip.classList.remove("visible");
    if (rail) {
      rail.addEventListener("pointerover", (e) => {
        const b = e.target.closest("button");
        if (b) show(b);
      });
      rail.addEventListener("pointerout", (e) => {
        if (!e.relatedTarget?.closest("#globalTools")) hide();
      });
      rail.addEventListener("focusin", (e) => {
        const b = e.target.closest("button");
        if (b) show(b);
      });
      rail.addEventListener("focusout", hide);
    }
  }
  // The Pine Editor gutter: keep line numbers in sync with the textarea.
  const codeArea = document.getElementById("wsCodeSource");
  const codeGutter = document.querySelector(".pineEditor__gutter");
  if (codeArea && codeGutter) {
    const syncGutter = () => {
      const lines = codeArea.value.split("\n").length;
      codeGutter.textContent = Array.from({ length: lines }, (_, i) => i + 1).join("\n");
    };
    codeArea.addEventListener("input", syncGutter);
    // Sync whenever the editor is shown.
    const observer = new MutationObserver(() => {
      if (!codeArea.parentElement?.hidden) syncGutter();
    });
    if (codeArea.parentElement) observer.observe(codeArea.parentElement, { attributes: true, attributeFilter: ["hidden"] });
    syncGutter();
  }
})();
