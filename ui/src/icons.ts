import type { PluginCategory, RoutingTopology } from "./types";

export const CATEGORY_COLOR: Record<PluginCategory, string> = {
  dynamics: "#eab308",
  distortion: "#f59e0b",
  amp: "#ef4444",
  cab: "#f97316",
  eq: "#94a3b8",
  modulation: "#3b82f6",
  delay: "#3ddc97",
  reverb: "#ec4899",
  pitch: "#a855f7",
  utility: "#64748b",
  other: "#9aa3ad",
};

export const CATEGORY_LABEL: Record<PluginCategory, string> = {
  dynamics: "Dynamics",
  distortion: "Drive / Fuzz",
  amp: "Amp / Model",
  cab: "Cab / IR",
  eq: "EQ / Filter",
  modulation: "Modulation",
  delay: "Delay",
  reverb: "Reverb",
  pitch: "Pitch",
  utility: "Utility",
  other: "Other",
};

export function blockGlyphSvg(uid: string, cat: PluginCategory): string {
  if (uid === "builtin:split") {
    return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12h6"/><path d="M9 12c3 0 3-5 6-5h6"/><path d="M9 12c3 0 3 5 6 5h6"/><path d="M18 4l3 3-3 3"/><path d="M18 14l3 3-3 3"/></svg>`;
  }
  if (uid === "builtin:mix") {
    return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 7h6c3 0 3 5 6 5h6"/><path d="M3 17h6c3 0 3-5 6-5"/><path d="M18 9l3 3-3 3"/></svg>`;
  }
  return categoryGlyphSvg(cat);
}

export function blockAccentColor(uid: string, cat: PluginCategory, customColor?: string | null): string {
  if (uid === "builtin:split") return "#06b6d4";
  if (uid === "builtin:mix") return "#38bdf8";
  const c = customColor?.trim();
  if (c && c.startsWith("#")) return c;
  return CATEGORY_COLOR[cat] || "#3ddc97";
}

export function categoryGlyphSvg(cat: PluginCategory): string {
  switch (cat) {
    case "dynamics":
      return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 12h5m6 0h5"/><path d="M9 7v10m6-10v10"/><path d="M7 10l2 2-2 2m10-4l-2 2 2 2"/></svg>`;
    case "distortion":
      return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12h3l2.5-6 3 12 2.5-9 2 3H21"/></svg>`;
    case "amp":
      return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="5" width="18" height="14" rx="2.5"/><path d="M3 10h18"/><circle cx="7.5" cy="7.5" r=".9" fill="currentColor"/><circle cx="11" cy="7.5" r=".9" fill="currentColor"/><circle cx="16.5" cy="7.5" r=".9" fill="currentColor"/><path d="M7 14.5h10"/></svg>`;
    case "cab":
      return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="4" y="4" width="16" height="16" rx="2.5"/><circle cx="12" cy="12" r="4.5"/><circle cx="12" cy="12" r="1.4" fill="currentColor"/></svg>`;
    case "eq":
      return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M6 5v14M12 5v14M18 5v14"/><circle cx="6" cy="9" r="2" fill="var(--panel-2)"/><circle cx="12" cy="15" r="2" fill="var(--panel-2)"/><circle cx="18" cy="11" r="2" fill="var(--panel-2)"/></svg>`;
    case "modulation":
      return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M3 12c2.5-6 5.5-6 8 0s5.5 6 10 0"/></svg>`;
    case "delay":
      return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M5 7v10M9.5 8.5v7M14 10v4M18.5 11v2"/></svg>`;
    case "reverb":
      return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 9c2-2 4-2 6 0s4 2 6 0 4-2 4 0M4 13c2-2 4-2 6 0s4 2 6 0 4-2 4 0M4 17c2-2 4-2 6 0s4 2 6 0 4-2 4 0"/></svg>`;
    case "pitch":
      return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 17L19 7"/><path d="M13 7h6v6"/></svg>`;
    case "utility":
      return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11 5L6 9H3v6h3l5 4V5z"/><path d="M15.5 8.5a5 5 0 010 7M18.5 6a8.5 8.5 0 010 12"/></svg>`;
    default:
      return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="5" y="5" width="14" height="14" rx="3"/><circle cx="12" cy="12" r="2.5"/></svg>`;
  }
}

export const ROUTING_META: Record<RoutingTopology, { name: string; pre: number; a: number; b: number; post: number }> = {
  straight: { name: "Straight Path (12)", pre: 12, a: 0, b: 0, post: 0 },
  middle_split442: { name: "Middle Split 4-4/2-2", pre: 4, a: 4, b: 2, post: 2 },
  middle_split333: { name: "Middle Split 3-3/3-3", pre: 3, a: 3, b: 3, post: 3 },
  middle_split522: { name: "Middle Split 5-2/2-3", pre: 5, a: 2, b: 2, post: 3 },
  immediate_split: { name: "Immediate Dual 6/6", pre: 0, a: 6, b: 6, post: 0 },
};

export function routingIconSvg(r: RoutingTopology): string {
  const m = ROUTING_META[r];
  if (r === "straight") {
    const rects = Array.from({ length: 12 }, (_, i) => `<rect x="${2 + i * 7}" y="8" width="5" height="5" rx="1" fill="currentColor"/>`).join("");
    return `<svg width="88" height="21" viewBox="0 0 88 21">${rects}</svg>`;
  }
  const cols = m.pre + Math.max(m.a, m.b) + m.post;
  const step = Math.min(8, Math.floor(84 / Math.max(cols, 1)));
  let svg = "";
  let x = 2;
  for (let i = 0; i < m.pre; i++) {
    svg += `<rect x="${x}" y="8" width="5" height="5" rx="1" fill="currentColor"/>`;
    x += step;
  }
  const splitX = x;
  for (let i = 0; i < m.a; i++) {
    svg += `<rect x="${splitX + i * step}" y="3" width="5" height="5" rx="1" fill="#3ddc97"/>`;
  }
  for (let i = 0; i < m.b; i++) {
    svg += `<rect x="${splitX + i * step}" y="13" width="5" height="5" rx="1" fill="#3b82f6"/>`;
  }
  x = splitX + Math.max(m.a, m.b) * step;
  for (let i = 0; i < m.post; i++) {
    svg += `<rect x="${x}" y="8" width="5" height="5" rx="1" fill="currentColor"/>`;
    x += step;
  }
  return `<svg width="88" height="21" viewBox="0 0 88 21">${svg}</svg>`;
}
