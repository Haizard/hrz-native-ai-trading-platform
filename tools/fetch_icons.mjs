// Generate ui/icons.js from a pinned Lucide release.
//
// Lucide is ISC-licensed and drawn on the 24px grid the design system uses.
// The generated file is committed: nothing downloads icons at runtime, and the
// page carries no dependency on a CDN.
import { writeFile } from "node:fs/promises";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "..");
const VERSION = "0.468.0";
const BASE = `https://cdn.jsdelivr.net/npm/lucide-static@${VERSION}/icons`;

const MAP = {
  dashboard: "layout-dashboard",
  chart: "chart-candlestick",
  studio: "wand-sparkles",
  community: "users",
  bots: "bot",
  account: "circle-user-round",
  search: "search",
  sun: "sun",
  moon: "moon",
  monitor: "monitor",
  plus: "plus",
  minus: "minus",
  close: "x",
  "chevron-up": "chevron-up",
  "chevron-down": "chevron-down",
  "arrow-up": "arrow-up",
  paperclip: "paperclip",
  "file-text": "file-text",
  "graduation-cap": "graduation-cap",
  "chevron-left": "chevron-left",
  "chevron-right": "chevron-right",
  play: "play",
  pause: "pause",
  stop: "square",
  alert: "bell",
  book: "book-open",
  trade: "arrow-left-right",
  settings: "settings",
  upload: "upload",
  download: "download",
  copy: "copy",
  check: "check",
  external: "external-link",
  filter: "filter",
  sort: "arrow-up-down",
  "more-horizontal": "ellipsis",
  "more-vertical": "ellipsis-vertical",
  "panel-left": "panel-left",
  "panel-right": "panel-right",
  "panel-bottom": "panel-bottom",
  refresh: "refresh-cw",
  trash: "trash-2",
  edit: "pencil",
  eye: "eye",
  "eye-off": "eye-off",
  lock: "lock",
  globe: "globe",
  user: "user",
  "log-out": "log-out",
  command: "command",
  wifi: "wifi",
  zap: "zap",
  layers: "layers",
  clock: "clock",
  "arrow-up-right": "arrow-up-right",
  "arrow-down-right": "arrow-down-right",
  maximize: "maximize-2",
  minimize: "minimize-2",
  split: "columns-2",
  grid: "grid-3x3",
  sparkles: "sparkles",
  image: "image",
  file: "file-text",
  link: "link",
  warning: "triangle-alert",
  info: "info",
  "check-circle": "circle-check",
  "x-circle": "circle-x",
  loader: "loader-circle",
  crosshair: "crosshair",
  camera: "camera",
  activity: "activity",
  sliders: "sliders-horizontal",
  // The chart rail (Task 14): five tool marks and the three group signs a
  // 28px square can carry without a label beside it.
  magnet: "magnet",
  "mouse-pointer-2": "mouse-pointer-2",
  "redo-2": "redo-2",
  ruler: "ruler",
  shapes: "shapes",
  square: "square",
  "trending-up": "trending-up",
  "undo-2": "undo-2",
  // Chart tool groups. The rail must show a real glyph for every group;
  // a missing sprite used to fall back to a letter and read as a bug.
  "align-horizontal-justify-center": "align-center-horizontal",
  "git-branch": "git-branch",
  diamond: "diamond",
  repeat: "repeat",
  "sticky-note": "sticky-note",
  "pencil-ruler": "pencil-ruler",
  star: "star",
  // Pane toolbar: the icons behind individual drawing tools, not only their
  // group signs. The flyout keeps its words; the collapsed bar is icon-only.
  type: "type",
  highlighter: "highlighter",
  "pen-line": "pen-line",
  brush: "brush",
  triangle: "triangle",
  "calendar-days": "calendar-days",
  waves: "waves",
  tag: "tag",
  flag: "flag",
  "move-vertical": "move-vertical",
  "move-horizontal": "move-horizontal",
  "move-right": "move-right",
  "arrow-right": "arrow-right",
  "rectangle-horizontal": "rectangle-horizontal",
  target: "target",
  "trending-down": "trending-down",
  "rotate-ccw": "rotate-ccw",
  "rotate-cw": "rotate-cw",
  // Top navigator and chart tools: each button gets its own representative mark.
  "messages-square": "messages-square",
  shield: "shield",
  "move-up-right": "move-up-right",
  "chart-line": "chart-line",
  "arrow-down": "arrow-down",
  "drafting-compass": "drafting-compass",
  "square-dashed": "square-dashed",
  "arrow-up-from-line": "arrow-up-from-line",
  "arrow-down-to-line": "arrow-down-to-line",
  "circle-dashed": "circle-dashed",
  egg: "egg",
  spline: "spline",
  "chevrons-right": "chevrons-right",
  "chart-spline": "chart-spline",
  "calendar-range": "calendar-range",
  "columns-3": "columns-3",
  fan: "fan",
  radar: "radar",
  orbit: "orbit",
  "circle-dot": "circle-dot",
  box: "box",
  compass: "compass",
  "grid-2x2": "grid-2x2",
  "layout-grid": "layout-grid",
  pentagon: "pentagon",
  hexagon: "hexagon",
  component: "component",
  "person-standing": "person-standing",
  "chevrons-up": "chevrons-up",
  "chevrons-down": "chevrons-down",
  "move-up": "move-up",
  "move-down": "move-down",
  "traffic-cone": "traffic-cone",
  combine: "combine",
  merge: "merge",
  "refresh-ccw": "refresh-ccw",
  "calendar-clock": "calendar-clock",
  "audio-waveform": "audio-waveform",
  "arrow-up-down": "arrow-up-down",
  calendar: "calendar",
  "chart-no-axes-combined": "chart-no-axes-combined",
  "chart-column": "chart-column",
  anchor: "anchor",
  "chart-no-axes-column": "chart-no-axes-column",
  "move-diagonal": "move-diagonal",
  scan: "scan",
  ungroup: "ungroup",
  "align-vertical-justify-center": "align-vertical-justify-center",
  "git-fork": "git-fork",
  "git-commit-horizontal": "git-commit-horizontal",
  "git-merge": "git-merge",
  "circle-arrow-up": "circle-arrow-up",
  "circle-arrow-down": "circle-arrow-down",
  "message-square-text": "message-square-text",
  route: "route",
  "columns-2": "columns-2",
  ratio: "ratio",
  "square-pen": "square-pen",
  pencil: "pencil",
  "code-xml": "code-xml",
  "square-split-horizontal": "square-split-horizontal",
};

const missing = [];
const list = Object.entries(MAP);
const bodies = new Array(list.length);
let next = 0;
async function worker() {
  while (next < list.length) {
    const index = next++;
    const [name, file] = list[index];
    const response = await fetch(`${BASE}/${file}.svg`);
    if (!response.ok) {
      missing.push(`${name} (${file})`);
      continue;
    }
    const svg = await response.text();
    bodies[index] = svg
      .replace(/^[\s\S]*?<svg[^>]*>/, "")
      .replace(/<\/svg>[\s\S]*$/, "")
      .replace(/\s*\n\s*/g, "")
      .trim();
  }
}
await Promise.all(Array.from({ length: 12 }, worker));
const entries = list.map(([name], i) => [name, bodies[i]]).filter(([, body]) => body !== undefined);
if (missing.length) {
  console.error(`Lucide ${VERSION} is missing: ${missing.join(", ")}`);
  process.exit(1);
}
entries.push(["circle", '<circle cx="12" cy="12" r="9"/>']);

const output = `// Generated by tools/fetch_icons.mjs from Lucide ${VERSION} (ISC).
// Do not edit by hand: change the map in the generator and rerun it.
(function () {
  const paths = {
${entries.map(([name, body]) => `    ${JSON.stringify(name)}: ${JSON.stringify(body)},`).join("\n")}
  };
  const NS = "http://www.w3.org/2000/svg";
  window.HRZUI = window.HRZUI || {};
  window.HRZUI.icon = function icon(name, options) {
    const { size = 16, label } = options || {};
    const svg = document.createElementNS(NS, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("width", String(size));
    svg.setAttribute("height", String(size));
    svg.setAttribute("fill", "none");
    svg.setAttribute("stroke", "currentColor");
    svg.setAttribute("stroke-width", "1.5");
    svg.setAttribute("stroke-linecap", "round");
    svg.setAttribute("stroke-linejoin", "round");
    if (label) {
      svg.setAttribute("role", "img");
      svg.setAttribute("aria-label", label);
    } else {
      svg.setAttribute("aria-hidden", "true");
    }
    svg.innerHTML = paths[name] || paths.circle;
    return svg;
  };
})();
`;
await writeFile(join(root, "frontend/app/ui/icons.js"), output, "utf8");
console.log(`wrote ui/icons.js with ${entries.length} icons`);
