// Shared mountable Clam Guard view module (standalone dashboard + Agy Deck embedded tab).
// Zero bridge/App() dependency, pure DOM createElement, scoped via local refs map under .mc-scope.

import { clampPercent, createBrightnessController } from "./brightness.ts";
import {
  computeOptimisticState,
  describeFanState,
  describeGuardStatus,
  describeSessionDisplay,
  describeThrottleSummary,
  fmtDur,
  formatThermalDisplay,
  I18N,
  mapBridgeError,
  MK,
  resolvePanelLang,
  t,
} from "./model.ts";
import type { BadgeKind, PanelLang, PanelSnapshot, SettingsState } from "./model.ts";
import { createHostRpcGate } from "./polling.ts";
import type { HostRpcGate, PollerMetrics } from "./polling.ts";

export type ThemePreference = "system" | "light" | "dark";
export type ErrSpec = readonly [key?: string, br?: string, raw?: string, vars?: Record<string, string | number>];
export type FeedbackState = readonly [k: "ok" | "er", sp: ErrSpec, retry: (() => void) | null];
export type EmptyState = readonly [sp?: ErrSpec, k?: string, r?: 1 | boolean];
export type ConfirmKey = "mac_lock" | "mac_sleep_display" | "mac_brightness_zero" | "mac_guard";
export type MacLogicalTool = "configure" | "set_brightness" | "lock_screen" | "sleep_display";

export interface MacToolResponse {
  ok: boolean; isError?: boolean; text?: string; errorKind?: string; errorDetail?: string;
  structuredContent?: PanelSnapshot & { errorKind?: string; errorDetail?: string; verified?: boolean; submitted?: boolean };
}
export interface MacViewHost {
  doc: Document; win?: Window & typeof globalThis; embedded: boolean; isHidden?: () => boolean;
  rpcGate?: HostRpcGate;
  callTool: (tool: MacLogicalTool, args: Record<string, unknown>, opts?: { timeout?: number }) => Promise<MacToolResponse>;
  copyText?: (text: string, okMsg?: string) => Promise<boolean>;
  notifyFlash?: (msg: string, tone?: "ok" | "er" | "wn") => void;
  requestRefresh: (fresh?: boolean) => Promise<unknown>;
  reconnectHost?: () => Promise<unknown>; isBridgeConnected?: () => boolean;
  confirmAction?: (req: { key: ConfirmKey; title: string; message: string; confirmLabel: string; danger?: boolean }) => Promise<boolean>;
  onLangChange?: (choice: string, resolved: PanelLang) => void; onThemeChange?: (pref: ThemePreference) => void;
  onAutoToggle?: (enabled: boolean) => void; onSaveSnapshot?: (snap: PanelSnapshot) => void; onSaveDismissed?: (list: string[]) => void;
  initialDismissed?: string[]; initialLang?: PanelLang; initialTheme?: ThemePreference; savedHostTheme?: "light" | "dark";
  initialSnapshot?: PanelSnapshot | null; bootStale?: boolean; usedCache?: boolean;
}
export interface MacViewState { lang?: PanelLang; snapshot?: PanelSnapshot | null; childError?: string | null; canCallTools: boolean; themePref?: ThemePreference; loadingInitial?: boolean; }
export interface MacViewHandle {
  update(state: MacViewState): void; applyToolSnapshot(snap: PanelSnapshot, wasPoll?: boolean): void;
  setLoading(busy: boolean, resetSwipe?: boolean): void; setBannerError(spec: ErrSpec | null): void;
  showEmpty(spec: EmptyState): void; setOffline(off: boolean): void; setPollerMetrics(metrics: PollerMetrics): void;
  syncHostLocale(locale: string | null | undefined): void; syncFromSettings(snap: PanelSnapshot): void;
  isBusy(): boolean; nextPollSeq(): number; curPollSeq(): number; getSnapshot(): PanelSnapshot | null;
  getHash(): string; getThemeState(): { themePref: ThemePreference; themeLocked: boolean; savedHostTheme: "light" | "dark" };
  destroy(): void;
}

type ConfirmSpec = readonly [key: ConfirmKey, titleKey: string, bodyKey: string, onConfirm: (d: string[] | null) => void, onCancel?: () => void];
type TimerId = ReturnType<typeof setTimeout> | null;
type CfgEntry = readonly [labelKey: string, attr: string, vals: readonly (string | number)[], settingKey?: keyof SettingsState, isNum?: 1];
interface RpcError extends Error { isBridge?: boolean; errorKind?: string; errorDetail?: string; }

const PR = [0, 20, 50, 80, 100] as const;
const MD = ["auto", "normal", "utility", "eco", "strict"] as const;
const AC_VALS = ["utility", "eco"] as const;
const TC_VALS = [0, 30, 50, 70] as const;
const AC = "aria-checked", AD = "aria-disabled", AP = "aria-pressed", AR = "ArrowRight", AL = "ArrowLeft";
const K_BT = "bright-track", K_TC = "textContent", K_SA = "setAttribute", K_GA = "getAttribute", K_DIS = "disabled", K_PD = "preventDefault", K_CE = "createElement", K_AP = "appendChild", K_ON = "addEventListener", K_HID = "hidden", K_STY = "style", K_SETT = "settings", K_DISP = "display", K_POL = "policy", K_LAS = "lockAutoSleep", K_GE = "guardEnabled", K_PIS = "pollIntervalSec", K_BPIS = "bgPollIntervalSec", K_GS = "guardStatus", K_CT = "cpuTopology", K_DC = "dismissedConfirms", K_TS = "timestamp", K_UCH = "unchanged", K_LID = "lidState", K_ASL = "asleep", K_DA = "displayAsleep";

const CFG: readonly CfgEntry[] = [
  ["c0", "th", ["system", "light", "dark"], "theme"],
  ["a1", "cl", ["auto", "en", "zh-CN"]],
  ["c7", "pl", [0, 3, 5, 10, 30], K_PIS, 1],
  ["c8", "bg", [0, 10, 30, 60, -1], K_BPIS, 1],
];

const KK: Record<string, string> = {
  no_builtin_display: "e4", invalid_brightness: "e5", config_failed: "e3", brightness_failed: "e1",
  sleep_failed: "e8", lock_failed: "e2", invalid_args: "e6", unknown_tool: "e7",
};

const M = Math, FIN = Number.isFinite, ARR = Array.isArray;
const num = (v: unknown, d = 0): number => (v != null && FIN(+v) ? +v : d);
const fx = (v: unknown, n = 1): string => num(v).toFixed(n);
const parseTh = (v: unknown): ThemePreference => (v === "light" || v === "dark" ? v : "system");

export function mountMacView(root: HTMLElement, host: MacViewHost): MacViewHandle {
  const doc = host.doc;
  const docEl = doc.documentElement;
  const win = host.win ?? (typeof window === "undefined" ? undefined : window);
  const embedded = host.embedded;
  const gate = host.rpcGate ?? createHostRpcGate();
  const refs = new Map<string, HTMLElement>();
  const regRef = (id: string, el: HTMLElement): HTMLElement => {
    if (id) refs.set(id, el);
    return el;
  };
  const $ = (id: string): HTMLElement | null =>
    refs.get(id) ?? (embedded ? null : doc.getElementById?.(id) ?? null);

  let scopeEl: HTMLElement = root;
  const st = globalThis.setTimeout;
  const ct = (id: TimerId): void => { if (id !== null) clearTimeout(id); };

  const dismissedSet = new Set<string>(host.initialDismissed ?? []);
  const mergeDismissed = (s?: SettingsState | null): void => {
    const arr = s?.[K_DC] ?? s?.dismissed_confirms;
    if (!ARR(arr)) return;
    let ch = 0;
    for (const k of arr) if (typeof k === "string" && k && !dismissedSet.has(k)) { dismissedSet.add(k); ch = 1; }
    if (ch) host.onSaveDismissed?.([...dismissedSet]);
  };

  let cur: PanelSnapshot | null = host.initialSnapshot ?? null;
  let conf: PanelSnapshot | null = host.initialSnapshot ?? null;
  let hash = cur?.hash || "";
  let loading = !cur;
  let first = !cur || !!host.usedCache || !!host.bootStale;
  let syncing = false, bSync = false, sleeping = false, locking = false, optB: number | null = null;
  let fb: FeedbackState | null = null, fbT: TimerId = null, netM: PollerMetrics | null = null, envK = "";
  let pend: Partial<SettingsState> | null = null, inF = false, gen = 0, pollSeq = 0;
  let drag = false, dragStartB = 20, defr = false, busyT: TimerId = null, spin = false, fails = 0, off = false;
  let bnrX = false, bnrE: ErrSpec | null = null, canT = false, autoEnabled = false, cfgO = false;
  let cfgT: TimerId = null, cpT: TimerId = null, cpOk = false, emp: EmptyState | null = null, rawS = "";
  let lockNotice: { verified: boolean; key: "s5" | "s6" } | null = null;
  let destroyed = false;
  let hostLoc: string | null = null;
  let lang: PanelLang = host.initialLang ?? resolvePanelLang({ settingsLang: cur?.[K_SETT]?.lang, bootLocale: cur?.locale });
  let I: Record<string, string> = lang === "zh-CN" ? I18N.zh : I18N.en;
  let lastSL: string | null = cur?.[K_SETT]?.lang ?? null;
  let activeConfirm: ConfirmSpec | null = null;
  let themePref: ThemePreference = host.initialTheme ?? parseTh(cur?.[K_SETT]?.theme);
  let savedHT: "light" | "dark" = host.savedHostTheme ?? ((cur?.[K_SETT]?.lastHostTheme ?? cur?.[K_SETT]?.last_host_theme) === "light" ? "light" : "dark");
  let themeLocked = false;

  mergeDismissed(cur?.[K_SETT]);
  if (!embedded && docEl) docEl.lang = lang;

  const tr = (k: string, v?: Record<string, string | number>): string => t(lang, k, v);
  const mN = (id: string): string => I[MK[id] || "m0"];
  const pL = (s: number): string => (s ? (s < 0 ? I.b4 : fmtDur(s, lang)) : I.m0);
  const ga = (e: Element | null | undefined, k: string): string | null => e?.[K_GA]?.(k) ?? null;
  const sa = (e: Element | null | undefined, k: string, v: string | number | boolean): void => {
    const s = "" + v;
    if (e && e[K_GA](k) !== s) e[K_SA](k, s);
  };
  const da = (e: Element | null | undefined, k: string): string | null => ga(e, "data-" + k);
  const sda = (e: Element | null | undefined, k: string, v: string | number | boolean): void => sa(e, "data-" + k, v);
  const qa = (s: string): HTMLElement[] => {
    if (!scopeEl) return [];
    const list = scopeEl.querySelectorAll?.(s);
    if (list && list.length > 0) return Array.from(list as Iterable<HTMLElement>);
    // Fallback walk for lightweight FakeElement mocks with minimal querySelectorAll
    const attrM = s.match(/^\[data-([a-z0-9-]+)\]$/i);
    if (attrM) {
      const key = `data-${attrM[1]}`;
      const out: HTMLElement[] = [];
      const walk = (n: HTMLElement) => {
        if (n.getAttribute?.(key) !== null) out.push(n);
        if (n.children) for (const c of Array.from(n.children as unknown as HTMLElement[])) walk(c);
      };
      walk(scopeEl);
      return out;
    }
    return [];
  };
  const q1 = (s: string): HTMLElement | null => scopeEl?.querySelector?.<HTMLElement>(s) ?? qa(s)[0] ?? null;

  const tx = (e: string | Element | null, v: unknown): void => {
    const el = typeof e === "string" ? $(e) : e, s = "" + (v ?? "");
    if (el && el[K_TC] !== s) el[K_TC] = s;
  };
  const vis = (e: string | HTMLElement | null, on: unknown): void => {
    const el = typeof e === "string" ? $(e) : e;
    if (el && el[K_HID] !== !on) el[K_HID] = !on;
  };
  const vtx = (id: string, s: string): void => { vis(id, s); if (s) tx(id, s); };
  const dis = (id: string, v: boolean): void => { const e = $(id) as HTMLButtonElement | null; if (e) e[K_DIS] = v; };
  const on = (o: EventTarget | null | undefined, ev: string, fn: (e: never) => void): void => { o?.[K_ON]?.(ev, fn as EventListener); };
  const offEv = (o: EventTarget | null | undefined, ev: string, fn: (e: never) => void): void => { o?.removeEventListener?.(ev, fn as EventListener); };
  const gOff = (d: PanelSnapshot | null | undefined): boolean => d?.[K_SETT]?.[K_GE] === false;
  const hasD = (d: PanelSnapshot | null | undefined): boolean => !!(d?.[K_DISP]?.available || d?.[K_LID] === "closed");
  const cS = (e: Event, s: string): HTMLElement | null => (e.target as Element | null)?.closest?.<HTMLElement>(s) ?? null;

  const fmtT = (iso?: string): string => {
    if (!iso) return "-";
    const d = new Date(iso);
    return FIN(d.getTime()) ? d.toTimeString().slice(0, 8) : iso;
  };
  const lidS = (l?: string): string => I[l === "closed" ? "r4" : l === "open" ? "r5" : "r2"];
  const pwrS = (p?: string, pct?: number | null): string => {
    const k = p === "battery" ? "r6" : p === "ac" ? "r7" : "";
    return k ? I[k] + (pct != null ? ` ${pct}%` : "") : I.r2;
  };
  const thI = (d: PanelSnapshot | null | undefined): readonly [string, BadgeKind] => formatThermalDisplay(d, lang);
  const GR: Record<string, readonly [string, BadgeKind, number?]> = {
    paused: ["g0", "wn", 1], protecting: ["g1", "ok"], thermal_cap: ["g2", "wn"], armed: ["g3", "ok"],
  };
  const grH = (d: PanelSnapshot | null | undefined): readonly [string, BadgeKind, boolean] => {
    const r: readonly [string, BadgeKind, number?] = GR[gOff(d) ? "paused" : d?.[K_GS] || "idle"] || ["g4", "t3"];
    return [I[r[0]], r[1], !!r[2]];
  };
  const effB = (d: PanelSnapshot | null | undefined): number | null => {
    const ds = d?.[K_DISP];
    return optB !== null ? optB : !ds ? null : d[K_LID] === "closed" || describeSessionDisplay(d)[K_ASL] ? ds.savedPercent ?? ds.percent ?? 20 : ds.percent ?? ds.savedPercent ?? null;
  };
  const setCls = (e: HTMLElement | null, c: string, enable: boolean): void => {
    if (!e) return;
    const p = (e.className || "").split(/\s+/).filter((x) => x && x !== c);
    if (enable) p.push(c);
    const n = p.join(" ");
    if (e.className !== n) e.className = n;
  };
  const isBrightMuted = (d: PanelSnapshot | null | undefined): boolean =>
    !!d && (d[K_LID] === "closed" || describeSessionDisplay(d)[K_ASL] === true);

  const paintCfm = (s = activeConfirm): void => {
    if (s) for (const [id, k] of [["cfm-t", s[1]], ["cfm-b", s[2]], ["cfm-rem", "q0"], ["cfm-no", "q1"], ["cfm-ok", "q2"]] as const) tx(id, I[k]);
  };
  function openConfirm(spec: ConfirmSpec): void {
    if (host.confirmAction) {
      void host.confirmAction({
        key: spec[0],
        title: I[spec[1]],
        message: I[spec[2]],
        confirmLabel: I.q2,
        danger: spec[0] !== "mac_guard",
      }).then((accepted) => {
        if (destroyed) return;
        if (accepted) spec[3](null);
        else spec[4]?.();
      });
      return;
    }
    if (embedded || dismissedSet.has(spec[0])) return spec[3](null);
    activeConfirm = spec;
    const chk = $("cfm-chk") as HTMLInputElement | null;
    if (chk) chk.checked = false;
    paintCfm(spec); vis("cfm-ov", 1); $("cfm-ok")?.focus?.();
  }
  function closeConfirm(accepted: boolean): void {
    const spec = activeConfirm;
    activeConfirm = null; vis("cfm-ov", 0);
    if (!spec) return;
    if (!accepted) return spec[4]?.();
    let nextList: string[] | null = null;
    if (($("cfm-chk") as HTMLInputElement | null)?.checked) {
      dismissedSet.add(spec[0]);
      nextList = [...dismissedSet];
      host.onSaveDismissed?.(nextList);
    }
    spec[3](nextList);
  }

  function mountDom(): void {
    const bootEl = !embedded ? $("boot-shell") || q1(".boot-frame") : null;
    if (bootEl) typeof bootEl.remove === "function" ? bootEl.remove() : vis(bootEl, 0);
    if (!doc[K_CE]) return;

    const mk = <K extends keyof HTMLElementTagNameMap>(t: K, c?: string | 0, id?: string): HTMLElementTagNameMap[K] => {
      const el = Object.assign(doc[K_CE](t), c ? { className: c } : {});
      if (id) {
        regRef(id, el);
        if (!embedded || id === "tc-grp") el.id = id;
        else sda(el, "mc", id);
      }
      return el;
    };
    const bt = (r: string, a: string, v: string | number): HTMLButtonElement => {
      const b = mk("button"); b.type = "button"; sa(b, "role", r); sda(b, a, v); return b;
    };
    type Kid = Spec | Node | string;
    type Spec = readonly [string, (string | 0)?, ...Kid[]];
    const nd = ([tag, at, ...kids]: Spec): HTMLElement => {
      let id = "";
      const [t0, ...cls] = tag.replace(/#([^.#]+)/, (_, m: string) => ((id = m), "")).split(".");
      const tn = t0 === "!" ? "button" : t0 === "s" ? "span" : t0 || "div";
      const e = mk(tn as "div", cls.join(" ") || 0, id || undefined);
      if (tn === "button") (e as unknown as HTMLButtonElement).type = "button";
      if (at) for (const kv of at.split(";")) {
        const i = kv.indexOf("="), k = i > 0 ? kv.slice(0, i) : kv, v = i > 0 ? kv.slice(i + 1) : "";
        k === "t" ? (e[K_TC] = v) : k === "h" ? (e[K_HID] = true) : k === "r" ? sa(e, "role", "radiogroup") : k === "a" ? sda(e, k, v) : sa(e, k, v);
      }
      for (const c of kids) e[K_AP](typeof c === "string" ? (c[0] === " " ? doc.createTextNode(c) : nd([c])) : ARR(c) ? nd(c as Spec) : (c as Node));
      return e;
    };
    const svgI = (d: string, ex?: readonly [string, string], cls?: string): SVGSVGElement => {
      const cns = <T extends "svg" | "path" | "circle" | "rect">(t: T) => doc.createElementNS("http://www.w3.org/2000/svg", t), s = cns("svg");
      if (cls) sa(s, "class", cls);
      sa(s, "viewBox", "0 0 16 16");
      const add = (tg: "path" | "circle" | "rect", at: string): void => {
        const p = cns(tg);
        for (const kv of at.split(";")) { const j = kv.indexOf("="); sa(p, kv.slice(0, j), kv.slice(j + 1)); }
        s[K_AP](p);
      };
      if (ex) add(ex[0] as "circle" | "rect", ex[1]);
      if (d) add("path", `d=${d}`);
      return s;
    };
    const ap = (id: string, ...specs: Kid[]): void => {
      const p = $(id);
      if (p?.[K_AP]) for (const sp of specs) p[K_AP](typeof sp === "string" ? nd([sp]) : ARR(sp) ? nd(sp as Spec) : (sp as Node));
    };
    const rw = (...c: Kid[]): Spec => [".r", 0, ...c], r1 = (...c: Kid[]): Spec => [".r.bt1", 0, ...c], rh = (id: string, ex?: Kid): Spec => rw([".f.lb.m0", 0, `s#${id}.el`], ex || "s"), bs = (id: string, cl: string, at: string): Spec => [`!.${cl}#${id}`, at];

    if (embedded) {
      const scRoot = mk("div", "mc-scope");
      sda(scRoot, "embedded", "1");
      scopeEl = scRoot;
      const empBox = nd([".c.card.ep.ew#emp", "h"]);
      const shEl = nd([".c.sh#shell", 0,
        ["#ce.bn", "data-k=wn;h", "s#cet"],
        ["#lock-bnr.bn", "data-k=ok;h", "s#lock-bnr-t"],
        [".gd#gd", 0,
          ["section.card.hero.fl#hero-c"],
          ["section.c.card#c1"],
          ["section.c.card#c2", 0, [".act2.bt1#c2f", 0, ["!.b.ns#sleep-btn", "a=sleep"], ["!.b.ns#lock-btn", "a=lock"]]],
          ["section.c.card#guard-card"],
          ["section.c.card#fan-card"],
          ["details.fl#diag-tray"],
        ],
      ]);
      scRoot.append(shEl, empBox);
      root.replaceChildren(scRoot);
    }

    if (!$("h-lid")) {
      if (!embedded) {
        ap("bnr", "s#bnr-t.el", [".f.g6", 0, bs("bnr-det", "b.s", "a=bnr-det;h"), bs("bnr-act", "b.s", "a=bnr-retry;h"), bs("bnr-x", "b.x", "a=bnr-dismiss;t=×")]);
        ap("cfg-drawer", rw([".f.lb", 0, "s#ch", ["s#co.bg", "data-k=ok;h"]], bs("cx", "b.x", "a=cx;t=×")), ["#ce.bn", "data-k=wn;h", "s#cet"], "#cr.c.bt1.g8", [".r.co.m", 0, ["s.mn.el", 0, "s#cf", " ", "s#cp"], bs("cb", "b.s", "a=cp")]);
      }
      const tiles = [["k0", "h-lid-d", "h-lid", "m.el", "h-lid-s"], ["k1", "h-scr-d", "h-scr", "m.el", "h-scr-s"], ["klk", "h-lck-d", "h-lck", "m.el", "h-lck-s"], ["k2", "h-thm-d", "h-thm", "m.el", "h-fan-s"]] as const;
      ap("hero-c", [".hg", 0, ...tiles.map(([k, d, v, sc, sub]): Spec =>
        ["", 0, `#${k}.kl`, [".hv", 0, `s#${d}`, [`s#${v}`, "t=-"]], [`#${sub}.${sc}`, "h"]]
      )]);
      ap("c1", rh("k7", ["s#mb.bg", "h"]), "#m-sum.m2.el", ["#mode-rail.sr", "r", ".th"], ["#ac-row.r.bt1", 0, "s#ac-lbl.m2", ["#ac-grp.ss.sg.sg2", "r"]], r1("s#k8.m2", [".f.g4", 0, bs("jd", "b.i.ns", "data-js=-1;t=−"), "s#sv.sv", bs("ji", "b.i.ns", "data-js=1;t=+"), ["!.sw.ns#ar", "role=switch;aria-checked=true;a=jauto", "s#ar-lbl", ["s.sw-tk", 0, "s.sw-th"]]]));
      ap("sleep-btn", svgI("M12.5 9.8A5 5 0 0 1 6.2 3.5a5 5 0 1 0 6.3 6.3Z"), "s#ks");
      ap("lock-btn", svgI("M5.5 7.5V5a2.5 2.5 0 0 1 5 0v2.5", ["rect", "x=3;y=7.5;width=10;height=6.5;rx=1.5"]), "s#k6");
      const c2 = $("c2"), c2f = $("c2f");
      if (c2) for (const sp of [
        rw([".f.lb.m0", 0, "s#k4.el", ["s#bt.bg", "h"]], ["s#bv.hn", "t=-"]),
        [".f.g6#b-row", 0, ["!.b.i.ns", "data-bs=-5;aria-label=-5%;t=−"], [`#${K_BT}.ns`, `role=slider;tabindex=0;aria-valuemin=0;aria-valuemax=100`, [".pr", 0, ".pf"], ".ph"], ["!.b.i.ns", "data-bs=5;aria-label=+5%;t=+"]],
        ["#prs-grp.ps", "r"], ["#bc.m", "h"], ["s#scr-foot.m.el", "h"],
      ] as Spec[]) c2.insertBefore(nd(sp), c2f);
      ap("guard-card", rh("k5", ["s#h-grd.bg", "t=-"]), "#gs.m2", [".c", 0, [".sw-row", 0, "s#ga-lbl.m2", ["!.sw.ns#guard-btn", "role=switch;aria-checked=true;a=guard", ["s.sw-tk", 0, "s.sw-th"]]], [".sw-row", 0, "s#las-lbl.m2", ["!.sw.ns#las-btn", "role=switch;aria-checked=true;a=las", ["s.sw-tk", 0, "s.sw-th"]]]], [".guard-cap.bt1", 0, "s#tc-lbl.m2", ["#tc-grp.ss.sg.mc-tc-grp", "r;style=--n:4"]]);
      ap("fan-card", rw([".f.lb.m0", 0, svgI("M8 8c0-3 2.5-4 3-2s-1 2-3 2m0 0c3 0 4 2.5 2 3s-2-1-2-3m0 0c0 3-2.5 4-3 2s1-2 3-2m0 0c-3 0-4-2.5-2-3s2 1 2 3", ["circle", "cx=8;cy=8;r=1.3"], "fg"), "s#k9"]), ["#fan-kpis.fan-kpis", 0, ["#fan-c1", 0, "s#fk1.kl", ["s#fk1v.fan-kv", "t=-"]], ["#fan-c2", 0, "s#fk2.kl", ["s#fk2v.fan-kv", "t=-"]]], "#fcap.m");
      ap("diag-tray", ["summary.r.ns", 0, ["s.f.g8.m0", 0, "s#kb.st", "s#tp.pv.m.el"], svgI("m6 12 4-4-4-4", undefined, "ci")], [".tb", 0, [".tp", 0, [".c", 0, "#kc.kl", [".cv", 0, ["s#dmu", "t=-"], "s#dmt.m2"], [".mb", 0, "#dmf.mf"], "#dc.m2"], [".c.tc", 0, "#kd.kl", ["#dld.cv", "t=-"], "#dsp.m2", "#ds.m2", "#dlm.m2"]], [".c.tc", 0, "#de.ev"], ["footer.r.co.m", 0, ["s#dh.el", 0, "s#dhi"], "s#ft"]]);
      if (!embedded) {
        ap("cfm-ov", [".c.card.cfm", "role=dialog;aria-modal=true", "#cfm-t.lb", "#cfm-b.m2", ["label.f.g6.ns.m2.ck", 0, ["input#cfm-chk", "type=checkbox"], "s#cfm-rem"], [".f.g6.cfma", 0, bs("cfm-no", "b", "a=cfm-no"), bs("cfm-ok", "b.cta", "a=cfm-ok")]]);
      }
      ap("emp", [".em.ee", 0, svgI("M3 4.5h10v6H3zM1.5 12.5h13"), "s.dt"], "#emp-msg.m2", [".f.g6", 0, bs("emp-btn", "b.cta", "a=refresh;h"), bs("emp-det", "b.s", "a=emp-det;h")]);
    }
    for (const [id, arr, a] of [["prs-grp", PR, "br"], ["mode-rail", MD, "m"], ["ac-grp", AC_VALS, "ac"], ["tc-grp", TC_VALS, "tc"]] as const) {
      const h = $(id);
      if (h?.[K_AP]) for (const v of arr) h[K_AP](bt("radio", a, v));
    }
    const cr = !embedded ? $("cr") : null;
    if (cr?.[K_AP]) {
      for (const [lk, a, vals] of CFG) {
        const row = mk("div", "c g4"), g = mk("div", "ss sg", a);
        row[K_AP](mk("span", "m2", "cl-" + lk));
        sa(g, "role", "radiogroup"); sa(g, K_STY, `--n:${vals.length}`);
        for (const v of vals) g[K_AP](bt("radio", a, v));
        row[K_AP](g); cr[K_AP](row);
      }
    }
  }

  const exErr = (e: unknown, fk: string): ErrSpec => {
    const o = e && typeof e === "object" ? (e as Partial<RpcError>) : null, k = o?.errorKind, raw = o?.errorDetail || o?.message || "" + (e || "");
    return k && KK[k] ? [KK[k], "", raw] : o?.isBridge ? ["", raw, raw] : [fk, "", raw];
  };
  const errT = (sp?: ErrSpec | null): string => (sp?.[1] ? mapBridgeError(sp[1], lang) : tr(sp?.[0] || "u4", sp?.[3]));
  const pRaw = (): void => {
    if (embedded) return;
    const s = rawS === "fb" ? (fb?.[0] === "er" ? fb[1]?.[2] : "") : rawS === "bnr" ? bnrE?.[2] : rawS === "emp" ? emp?.[0]?.[2] : "";
    if (!s) rawS = "";
    vtx("raw", s || "");
  };
  const det = (id: string, has: unknown, k: string): void => { vis(id, has); if (has) tx(id, rawS === k ? I.x2 : I.kb); };
  const setFb = (k: "ok" | "er", sp: ErrSpec, retry: (() => void) | null = null): void => {
    fb = [k, sp, retry];
    if (rawS === "fb") rawS = "";
    ct(fbT);
    if (k === "ok") fbT = st(() => { fb = null; patchFb(); }, 2400);
    if (embedded) {
      const msg = k === "er" ? errT(sp) : tr(sp[0] || "s1", sp[3]);
      host.notifyFlash?.(msg, k);
    }
    patchFb();
  };
  const setOk = (key: string, vars?: Record<string, string | number>): void => setFb("ok", [key, "", "", vars]);
  const setErr = (e: unknown, fk: string, r?: () => void): void => setFb("er", exErr(e, fk), r ?? null);

  function patchFb(): void {
    const p = $("fb-p");
    if (!p) return;
    if (syncing || bSync) {
      vis(p, 1); sda(p, "k", "ac"); vis("fb-d", 1); tx("fb-t", I.s0); vis("fb-det", 0); vis("fb-r", 0);
    } else if (fb) {
      const [fk, sp, rt] = fb, er = fk === "er";
      vis(p, 1); sda(p, "k", fk); vis("fb-d", 0);
      tx("fb-t", er ? errT(sp) : `✓ ${tr(sp[0] || "s1", sp[3])}`);
      det("fb-det", er && sp[2], "fb"); vis("fb-r", er && rt);
      if (er && rt) tx("fb-r", I.r0);
    } else vis(p, 0);
    pRaw();
  }

  function patchDot(d: PanelSnapshot | null = cur): void {
    const p = d?.[K_POL]?.profile || "normal", thK = d ? thI(d)[1] : "ok", grP = d ? grH(d)[2] : false, hd = $("hd");
    if (!hd) return;
    sda(hd, "st", off || bnrE || p === "strict" || thK === "er" || d?.degraded ? "err" : grP || p === "utility" || p === "eco" || thK === "wn" ? "wait" : "run");
    hd.title = d?.degraded ? I.x0 : "";
  }

  function patchBnr(): void {
    const b = $("bnr");
    if (!b) return;
    if ((bnrE || off) && !bnrX) {
      const net = netM, s = M.max(1, M.round((net?.currentIntervalMs || 5e3) / 1e3));
      vis(b, 1); sda(b, "k", bnrE ? "er" : "wn");
      tx("bnr-t", bnrE ? errT(bnrE) : `${I.b0} · ${canT && net?.enabled ? tr("b1", { dur: fmtDur(s, lang) }) : I.b2}`);
      det("bnr-det", bnrE?.[2], "bnr"); vis("bnr-act", 1); tx("bnr-act", I.r0);
    } else {
      vis(b, 0); if (rawS === "bnr") rawS = "";
    }
    pRaw();
  }

  const onOk = (): void => {
    const w = off || bnrE;
    fails = 0; off = bnrX = first = false; bnrE = null;
    if (rawS === "bnr") rawS = "";
    patchDot(); patchBnr(); if (w && !embedded) setOk("s2");
  };

  function syncSnap(p: PanelSnapshot): void {
    const s = p?.[K_SETT];
    if (!s) return;
    mergeDismissed(s);
    const lht = s.lastHostTheme ?? s.last_host_theme;
    if (lht === "light" || lht === "dark") savedHT = lht;
    if (!embedded && !themeLocked && s.theme) {
      const nt = parseTh(s.theme);
      if (nt !== themePref) { themePref = nt; host.onThemeChange?.(nt); }
    }
    if (!embedded) {
      const nl = s.lang ?? null;
      if (nl !== lastSL) {
        lastSL = nl;
        host.onLangChange?.(nl ?? "auto", resolvePanelLang({ saved: nl, settingsLang: nl, hostLocale: hostLoc, bootLocale: p.locale }));
        const r = resolvePanelLang({ saved: nl, settingsLang: nl, hostLocale: hostLoc, bootLocale: p.locale });
        if (r !== lang) { lang = r; patchI18n(); }
      }
    }
  }

  function applyData(p: PanelSnapshot | null | undefined): void {
    if (!p || typeof p !== "object") return;
    if (p.hash) hash = p.hash;
    if (p[K_UCH]) {
      const t0 = p[K_TS];
      if (cur && t0) {
        cur = { ...cur, [K_TS]: t0 };
        if (conf) { conf = { ...conf, [K_TS]: t0 }; host.onSaveSnapshot?.(conf); }
      }
      return;
    }
    conf = p;
    cur = syncing && cur?.[K_SETT] ? computeOptimisticState(p, cur[K_SETT]) : p;
    syncSnap(p); host.onSaveSnapshot?.(p);
  }

  function renderEmp(): void {
    if (!emp) return;
    vis("boot-shell", 0); vis("shell", 0); vis("emp", 1);
    tx("emp-msg", emp[0] ? errT(emp[0]) : I[emp[1] || "r1"]);
    vis("emp-btn", emp[2]); if (emp[2]) tx("emp-btn", I.r0);
    det("emp-det", emp[0]?.[2], "emp"); pRaw();
  }
  const showEmpty = (s: EmptyState): void => { emp = s; if (rawS === "emp") rawS = ""; renderEmp(); };

  function patchI18n(): void {
    if (!embedded && docEl) docEl.lang = lang;
    I = lang === "zh-CN" ? I18N.zh : I18N.en;
    for (const id of "k0,k1,klk,k2,k3,k4,k5,k6,ks,k7,k8,k9,ka,kb,kc,kd".split(",")) tx(id, I[id]);
    tx("ar-lbl", I.ar); tx("ga-lbl", I.ga);
    for (const [id, k] of [["ac-lbl", "c3"], ["tc-lbl", "c4"], ["las-lbl", "kl2"], ["ch", "a2"], ["cf", "c9"], ["cet", "cc"]] as const) tx(id, I[k]);
    tx("cb", cpOk ? `✓ ${I.cb}` : I.ca);
    for (const [lk] of CFG) tx("cl-" + lk, I[lk]);
    for (const p of "auto-chip:a0,lang-grp:a1,cfg-btn:a2,sleep-btn:ks,lock-btn:k6,las-btn:kl2,guard-btn:ga,ar:ar,refresh-btn:a4,bnr-x:a5,cx:a5,jd:a6,ji:a7".split(",")) {
      const [s, k] = p.split(":");
      sa($(s), "aria-label", I[k]);
    }
    for (const b of qa("button")) {
      let v = da(b, "br");
      if (v !== null) { tx(b, `${+v}%`); continue; }
      v = da(b, "m") || da(b, "ac");
      if (v) { tx(b, mN(v)); continue; }
      v = da(b, "tc");
      if (v !== null) { tx(b, +v ? `${+v}%` : I.dk); continue; }
      v = da(b, "pl") ?? da(b, "bg");
      if (v !== null) { tx(b, pL(+v)); continue; }
      v = da(b, "cl");
      if (v) { tx(b, v === "auto" ? I.c2 : v === "en" ? "English" : "简体中文"); continue; }
      v = da(b, "th");
      if (v) { tx(b, v === "light" ? I.c5 : v === "dark" ? I.c6 : I.c1); continue; }
      v = da(b, "lg");
      if (v) sa(b, AP, v === lang);
    }
    paintCfm();
  }

  const grp = (a: string, val: string, en: boolean, ak = AC, onEl?: (b: HTMLElement, sel: boolean) => void): void => {
    for (const b of qa(`[data-${a}]`)) {
      const sel = da(b, a) === val;
      (b as HTMLButtonElement)[K_DIS] = !en; sa(b, ak, sel); onEl?.(b, sel);
    }
  };

  function patchChrome(): void {
    const net = netM, ts = cur?.[K_TS], paused = !!(cur && (gOff(cur) || cur[K_GS] === "paused")), ch = $("auto-chip") as HTMLButtonElement | null, en = canT && !!net?.enabled;
    if (ts) tx("ht", fmtT(ts));
    tx("ft", net?.pausedHidden ? I.b4 : net?.inBackground ? I.b3 : "");
    if (ch) {
      const s = M.max(1, M.round((net?.currentIntervalMs || 3e3) / 1e3));
      ch[K_DIS] = !canT; sda(ch, "on", en); sda(ch, "ps", paused); sa(ch, AP, en);
      ch.title = ts ? tr("b5", { t: fmtT(ts) }) : "";
      tx($("auto-lbl") || ch.lastElementChild, en ? tr("b6", { dur: fmtDur(s, lang, 1) }) : I.b7);
    }
    const sd = describeSessionDisplay(cur, lang), asleep = sd.asleep === true, locked = sd.locked === true;
    dis("sleep-btn", sleeping || !canT || asleep); tx("ks", asleep ? I.r3 : I.ks); sda($("sleep-btn"), "asleep", asleep);
    dis("lock-btn", locking || !canT || locked); tx("k6", locked ? I.r9 : I.k6); sda($("lock-btn"), "locked", locked);
    dis("refresh-btn", !!host.isBridgeConnected?.() && !canT); sda($("refresh-btn"), "busy", spin);
    sa($("cfg-btn"), "aria-expanded", cfgO); sa($("int-btn"), "aria-expanded", cfgO);
    vis("cfg-drawer", cfgO); vis("swp", first && cur); patchDot(); patchFb(); patchBnr();
  }

  function patchBright(pct: number, ok = true, sv = ok, muted = isBrightMuted(cur)): void {
    tx("bv", sv ? `${pct}%` : "-");
    const trk = $(K_BT);
    if (trk) { trk[K_STY].setProperty("--pct", `${pct}%`); sa(trk, "aria-valuenow", pct); sa(trk, AD, !ok); trk.tabIndex = ok ? 0 : -1; }
    for (const id of ["bv", "b-row", K_BT, "prs-grp"]) setCls($(id), "b-muted", muted);
    for (const b of qa("[data-bs],[data-br]")) { (b as HTMLButtonElement)[K_DIS] = !ok; const v = da(b, "br"); if (v !== null) sa(b, AC, sv && +v === pct); }
  }

  function patchEnv(d: PanelSnapshot, prof: string, het: boolean, nice: number): void {
    const el = $("de");
    if (!el) return;
    const es = Object.entries(d.envVars || {}), qos = prof === "normal" ? "" : I[prof === "utility" ? "p1" : het ? "p2" : "p3"];
    const k = `${lang}|${prof}|${qos}|${nice}|${es.map((x) => x.join("=")).join(";")}`;
    if (k === envK) return;
    envK = k;
    if (!el.replaceChildren || !doc[K_CE]) return tx(el, I.p0);
    const mk = (c: string, p: string, v?: string): HTMLSpanElement => {
      const s = doc[K_CE]("span"); s.className = c;
      if (v === undefined) s[K_TC] = p;
      else { if (p) s[K_AP](doc.createTextNode(p)); const b = doc[K_CE]("strong"); b[K_TC] = v; s[K_AP](b); }
      return s;
    };
    el.replaceChildren(...(es.length ? [...(qos ? [mk("et", "", qos)] : []), ...(nice > 0 ? [mk("et", "", tr("p4", { n: nice }))] : []), ...es.map(([x, v]) => mk("et", `${x}=`, "" + v))] : [mk("m2", I.p0)]));
  }

  const setBg = (id: string, text: string, k: BadgeKind = "in", tip = ""): void => {
    const e = $(id);
    if (e) { vis(e, text); if (text) { sda(e, "k", k); tx(e, text); e.title = tip; } }
  };

  function patchAll(d: PanelSnapshot | null): void {
    if (!d) return;
    if (drag) { defr = true; return; }
    defr = false; emp = null; if (rawS === "emp") rawS = "";
    vis("boot-shell", 0); vis("shell", 1); vis("emp", 0);
    const p = d[K_POL] || {}, s = d[K_SETT] || {}, disp = d[K_DISP] || {}, h = d.host || {}, ct0 = d[K_CT] || {}, lid = d[K_LID], pwr = d.powerSource, bp0 = d.batteryPct;
    const rm = h.memory || {}, ov = s.modeOverride || "auto", prof = p.profile || "normal", pL0 = mN(prof), cl = lid === "closed";
    const sp = d.paths?.settingsPath || "", dispOk = hasD(d), bV = effB(d) ?? 20, rest = disp.savedPercent ?? bV;
    const [thL, thK] = thI(d), [grL, grK, grP] = grH(d), sd = describeSessionDisplay(d, lang), fi = describeFanState(d.fan, lang, grP);

    patchDot(d);
    const scrK: BadgeKind = sd[K_ASL] ? "in" : sd[K_ASL] === false ? "ok" : "t3";
    const lckK: BadgeKind = sd.locked === true ? "wn" : sd.locked === false ? "ok" : "t3";
    const sleepCfg = d.clamshellCausesSleep === "no" ? I.df : d.clamshellCausesSleep === "yes" ? I.dg : "";
    const lpmStr = `${I.dh}${lang === "zh-CN" ? "" : " "}${d.lowPowerMode == 1 ? I.di : d.lowPowerMode == 0 ? I.dj : "—"}`;

    const rawT = d.temperatureC ?? d.temperature_c, hasTemp = rawT != null && FIN(+rawT);
    const thWord = thL.split(" · ")[0];
    const thVal = hasTemp ? `${(+rawT).toFixed(1)}°C` : thWord !== I.r2 ? thWord : "—";
    const thSub = hasTemp && thWord !== I.r2 ? thWord : "";
    for (const [id, k, x] of [
      ["h-lid", lid === "open" ? "ok" : cl ? "ac" : "t3", lid === "open" || cl ? lidS(lid) : "—"],
      ["h-scr", scrK, sd.displayText || "—"],
      ["h-lck", lckK, sd.lockText || "—"],
      ["h-thm", thK, thVal],
    ] as const) {
      sda($(id + "-d"), "k", k); tx(id, x);
    }
    const asl = sd[K_ASL] === true, muted = cl || asl;
    vtx("h-lid-s", sleepCfg);
    vtx("h-scr-s", "");
    vtx("h-lck-s", "");
    vtx("h-fan-s", thSub);

    setBg("bt", cl ? I.r4 : asl ? I.r3 : !gOff(d) && d[K_GS] === "thermal_cap" ? I.d5 : "", cl || asl ? "t3" : "wn");
    patchBright(bV, canT && dispOk, dispOk, muted);
    const cap = !dispOk ? I.d1 : cl ? `${I.r4} · ${tr("dm", { n: rest })}` : asl ? tr("dm", { n: rest }) : !gOff(d) && d[K_GS] === "thermal_cap" ? I.d5 : "";
    vis("bc", cap);

    setBg("h-grd", grL, grK);
    const gOn = !gOff(d), gBtn = $("guard-btn") as HTMLButtonElement | null;
    if (gBtn) { gBtn[K_DIS] = !canT; sda(gBtn, "on", gOn); sda(gBtn, "ps", grP); sa(gBtn, AC, gOn); }
    const lasOn = (s[K_LAS] ?? s.lock_auto_sleep) !== false, lasBtn = $("las-btn") as HTMLButtonElement | null;
    if (lasBtn) { lasBtn[K_DIS] = !canT || !gOn; sda(lasBtn, "on", gOn && lasOn); sa(lasBtn, AC, gOn && lasOn); }
    grp("tc", "" + num(s.thermalBrightCapPct), canT);
    const rail = $("mode-rail");
    if (rail) {
      rail[K_STY].setProperty("--idx", "" + M.max(0, MD.indexOf(ov as (typeof MD)[number])));
      grp("m", ov, canT, AC, (b, sel) => { b.tabIndex = canT && sel ? 0 : -1; });
    }
    vis("ac-row", ov === "auto");
    grp("ac", s.acClosedProfile || "utility", canT);
    setBg("mb", p.modeSource === "manual" ? I.b7 : prof !== "normal" ? pL0 : "", p.modeSource === "manual" ? "ac" : prof === "strict" ? "er" : "wn");
    const tot = num(ct0.total, 8), jobs = num(p.maxJobs, tot), jobsOver = (s.maxJobsOverride ?? 0) > 0;
    const arBtn = $("ar") as HTMLButtonElement | null;
    if (arBtn) { arBtn[K_DIS] = !canT; sa(arBtn, AC, !jobsOver); }
    dis("jd", !canT || !jobsOver || jobs <= 1); dis("ji", !canT || !jobsOver || jobs >= tot);

    const fList = d.fan?.fans || [], z = lang === "zh-CN";
    const fmtR = (r: unknown): string => `${M.max(0, M.round(num(r))).toLocaleString("en-US")} RPM`;
    if (d.fan?.status === "ok" && fList.length >= 2) {
      tx("fk1", z ? "左" : "Left"); tx("fk1v", fmtR(fList[0].rpm));
      tx("fk2", z ? "右" : "Right"); tx("fk2v", fmtR(fList[1].rpm));
      vis("fan-c2", 1);
    } else if (d.fan?.status === "ok" && fList.length === 1) {
      tx("fk1", I.k9); tx("fk1v", fmtR(fList[0].rpm)); vis("fan-c2", 0);
    } else {
      tx("fk1", I.k9); tx("fk1v", fi.rpmText); vis("fan-c2", 0);
    }
    const pC = num(ct0.performanceCores), eC = num(ct0.efficiencyCores), het = pC > 0, topo = het ? `${pC}P+${eC}E` : tr("d7", { n: tot });
    const memP = clampPercent(rm.usedPct), up = tr("d6", { dur: fmtDur(h.uptimeSeconds, lang) }), ld = (h.loadAvg || []).map((v) => fx(v, 2)).join(" · ");
    const mv = h.macosVersion && h.macosVersion !== "macOS" ? `macOS ${h.macosVersion}` : "macOS", dsParts = [sleepCfg, sd.combined].filter(Boolean);
    const pwrPart = pwr === "ac" || pwr === "battery" ? pwrS(pwr, bp0) : "";
    for (const [id, v] of [
      ["m-sum", describeThrottleSummary(d, lang)], ["bc", cap],
      ["scr-foot", ""], ["gs", describeGuardStatus(d, rest, lang)], ["sv", `${jobs}`],
      ["fcap", fi.caption], ["tp", `${topo} · ${tr("db", { n: memP })}`], ["dmu", fx(rm.usedGb)],
      ["dmt", `/ ${fx(rm.totalGb)} GB (${memP}%)`], ["dc", `${topo} · ${tr("dc", { n: fx(rm.compressedGb) })}`],
      ["dld", `${I.dd} ${ld || "-"}`], ["dsp", d.cpuSpeedLimitPct != null ? `${tr("de", { n: num(d.cpuSpeedLimitPct, 100) })} · ${up}` : up],
      ["ds", dsParts.length ? dsParts.join(" · ") : "—"], ["dlm", pwrPart ? `${pwrPart} · ${lpmStr}` : lpmStr], ["dhi", `${h.hostname || "Mac"} · ${h.chip || "Mac"} · ${mv}`], ["cp", sp || "~/…/settings.json"],
    ] as const) tx(id, v);
    const dmf = $("dmf"); if (dmf) { sda(dmf, "k", memP >= 85 ? "er" : memP >= 60 ? "wn" : "ok"); dmf[K_STY].width = `${memP}%`; }
    patchEnv(d, prof, het, p.niceLevel ?? 0); vis("ce", d.settingsError);
    if (embedded) {
      const lb = $("lock-bnr");
      if (lb) {
        vis(lb, !!lockNotice);
        if (lockNotice) { sda(lb, "k", lockNotice.verified ? "ok" : "wn"); tx("lock-bnr-t", I[lockNotice.key]); }
      }
    }
    if (!embedded) {
      for (const [, a, , key, isN] of CFG) grp(a, a === "cl" ? s.lang || "auto" : a === "th" ? themePref : "" + (isN ? num(key ? s[key] : 0) : (key && s[key]) || "utility"), a === "th" || canT);
    }
    const dh = $("dh"); if (dh) dh.title = sp; patchChrome();
  }

  async function rpc(tool: MacLogicalTool, args: Record<string, unknown>): Promise<MacToolResponse & PanelSnapshot> {
    let res: MacToolResponse;
    try { res = await host.callTool(tool, args); }
    catch (err) { const e: RpcError = err instanceof Error ? err : new Error("" + err); e.isBridge = true; throw e; }
    const sc = res?.structuredContent as (PanelSnapshot & { errorKind?: string; errorDetail?: string; verified?: boolean; submitted?: boolean }) | undefined;
    if (!res?.ok || res?.isError || !sc) {
      const err: RpcError = new Error(res?.text || "RPC error");
      if (res?.errorKind || sc?.errorKind) err.errorKind = res?.errorKind ?? sc?.errorKind;
      if (res?.errorDetail || sc?.errorDetail) err.errorDetail = res?.errorDetail ?? sc?.errorDetail;
      throw err;
    }
    onOk();
    return { ...sc, ...res, structuredContent: sc } as MacToolResponse & PanelSnapshot;
  }

  const bCtrl = createBrightnessController<PanelSnapshot>({
    setter: (percent) => (
      pollSeq++,
      gate.runAction(async () => {
        if (destroyed) return cur as PanelSnapshot;
        const r = await rpc("set_brightness", { percent });
        const sc = r.structuredContent ?? r;
        pollSeq++;
        if (sc && !destroyed) applyData(sc);
        return sc;
      })
    ),
    onOptimistic: (p) => { optB = p; patchBright(p, canT, true); },
    onSyncChange: (s) => { bSync = s; patchFb(); },
    onCommit: (sc, target) => {
      optB = null;
      const a = sc?.brightnessAction, isT = a?.mode === "saved_target";
      patchAll(cur); setOk(isT ? "s3" : "s4", { n: isT ? a?.savedPercent ?? target : a?.percent ?? target });
    },
    onRollback: (err, target) => {
      optB = null;
      if (cur) patchAll(cur);
      else { const ok = hasD(cur); patchBright(effB(cur) ?? 20, canT && ok, ok); }
      setErr(err, "e1", () => void setB(target));
    },
  });

  const setB = (v: number, imm = true): Promise<void> | undefined => bCtrl.schedule(v, { immediate: imm });
  const qD = (d: string[] | null, fn: () => unknown): void => { if (d) queueCfg({ [K_DC]: d }); fn(); };
  const requestBrightness = (target: number, imm = true, prevVal = effB(cur) ?? 20): void => {
    const clamped = clampPercent(target);
    if (clamped === 0 && prevVal > 0 && (host.confirmAction || !dismissedSet.has("mac_brightness_zero"))) {
      return openConfirm([
        "mac_brightness_zero", "b8", "qb",
        (d) => qD(d, () => setB(0, true)),
        () => { optB = null; const ok = hasD(cur); patchBright(effB(cur) ?? prevVal, canT && ok, ok); },
      ]);
    }
    void setB(clamped, imm);
  };

  const runAct = async (lk: 0 | 1): Promise<void> => {
    if ((lk ? locking : sleeping) || !canT) return;
    const invalidated = gate.isBusy();
    lk ? (locking = true) : (sleeping = true);
    pollSeq++;
    patchChrome();
    try {
      let ran = false;
      await gate.runAction(async () => {
        if (destroyed) return;
        ran = true;
        const r = await rpc(lk ? "lock_screen" : "sleep_display", {});
        if (destroyed) return;
        pollSeq++;
        const sc = (r.structuredContent ?? r) as PanelSnapshot & { verified?: boolean };
        const ok = lk ? sc?.verified !== false : sc?.[K_DA] === true;
        if (lk) lockNotice = { verified: ok, key: ok ? "s6" : "s5" };
        if (cur && ok) {
          cur = lk ? { ...cur, screenLocked: true } : { ...cur, [K_DA]: true, [K_DISP]: cur[K_DISP] ? { ...cur[K_DISP], [K_ASL]: true, confirmedAsleep: true } : cur[K_DISP] };
          patchAll(cur);
        } else if (lk && cur) {
          patchAll(cur);
        }
        setOk(lk ? (ok ? "s6" : "s5") : ok ? "s7" : "s8");
      });
      if (ran && !destroyed) void host.requestRefresh(true);
    } catch (e) {
      if (!destroyed) {
        setErr(e, lk ? "e2" : "e8", () => void runAct(lk));
        if (invalidated) void host.requestRefresh(false);
      }
    }
    finally { lk ? (locking = false) : (sleeping = false); if (!destroyed) patchChrome(); }
  };

  async function flushQ(): Promise<void> {
    if (destroyed || inF || !pend) return;
    inF = syncing = true; patchFb();
    try {
      while (pend && !destroyed) {
        const patch: Partial<SettingsState> = pend, g = gen; pend = null;
        try {
          pollSeq++;
          await gate.runAction(async () => {
            if (destroyed) return;
            const r = await rpc("configure", patch as Record<string, unknown>);
            if (destroyed) return;
            const sc = (r.structuredContent ?? r) as PanelSnapshot;
            pollSeq++; conf = sc; if (sc.hash) hash = sc.hash; syncSnap(sc); host.onSaveSnapshot?.(sc);
            const ok = g === gen && !pend;
            cur = ok ? sc : cur?.[K_SETT] ? computeOptimisticState(sc, cur[K_SETT]) : sc;
            if (ok) {
              patchAll(cur); setOk("s1");
              if (cfgO) { tx("co", `✓ ${I.s1}`); vis("co", 1); ct(cfgT); cfgT = st(() => vis("co", 0), 2200); }
            }
          });
        } catch (err) {
          if (destroyed) return;
          if (pend) { pend = { ...patch, ...(pend as Partial<SettingsState>) }; continue; }
          cur = conf; patchAll(cur); setErr(err, "e3", () => queueCfg(patch)); break;
        }
      }
    } finally {
      inF = false; syncing = !destroyed && !!pend;
      if (!destroyed) { patchFb(); if (pend) void flushQ(); }
    }
  }

  const queueCfg = (p: Partial<SettingsState>): void => {
    gen++; pend = { ...(pend || {}), ...p }; syncing = true;
    if (cur) { cur = computeOptimisticState(cur, p); patchAll(cur); }
    void flushQ();
  };

  const applyLang = (): void => { cur ? patchAll(cur) : (renderEmp(), patchChrome()); };
  const setLang = (ch: string): void => {
    const nl = ch === "auto" ? null : ch;
    lastSL = nl;
    lang = (nl as PanelLang | null) || resolvePanelLang({ hostLocale: hostLoc, bootLocale: cur?.locale });
    host.onLangChange?.(ch, lang);
    patchI18n(); applyLang();
    if (canT) queueCfg({ lang: ch });
  };
  const setTheme = (ch: string): void => {
    const nt = parseTh(ch);
    themeLocked = true; themePref = nt; host.onThemeChange?.(nt);
    if (cur) patchAll(cur);
    if (canT) queueCfg({ theme: nt });
  };

  const pctPtr = (trk: HTMLElement, x: number): number => {
    const r = trk.getBoundingClientRect();
    return r.width ? clampPercent(((x - r.left) / r.width) * 100) : effB(cur) ?? 20;
  };

  const onClick = (e: MouseEvent): void => {
    if (activeConfirm && e.target === $("cfm-ov")) return closeConfirm(false);
    const b = cS(e, "button") as HTMLButtonElement | null;
    if (!b || b[K_DIS]) return;
    const a = da(b, "a");
    if (a === "cfm-ok" || a === "cfm-no") return closeConfirm(a === "cfm-ok");
    if (a === "refresh" || a === "bnr-retry") return void (host.isBridgeConnected?.() || embedded ? canT && host.requestRefresh(true) : host.reconnectHost?.());
    if (a === "bnr-dismiss") { bnrX = true; return patchBnr(); }
    if (a === "retry") return void fb?.[2]?.();
    if (a === "fb-det" || a === "bnr-det" || a === "emp-det") {
      const k = a.slice(0, -4);
      rawS = rawS === k ? "" : k;
      return k === "fb" ? patchFb() : k === "bnr" ? patchBnr() : renderEmp();
    }
    if (a === "cfg" || a === "cx") { cfgO = a === "cfg" ? !cfgO : false; return patchChrome(); }
    if (a === "cp") {
      const p = $("cp")?.[K_TC];
      if (!p) return;
      const ok = (): void => { cpOk = true; tx("cb", `✓ ${I.cb}`); ct(cpT); cpT = st(() => { cpOk = false; tx("cb", I.ca); }, 2e3); };
      if (host.copyText) void host.copyText(p, I.cb).then(ok, ok);
      else typeof navigator < "u" && navigator.clipboard?.writeText ? void navigator.clipboard.writeText(p).then(ok, ok) : ok();
      return;
    }
    const lg = da(b, "lg"), cl = da(b, "cl"), th = da(b, "th");
    if (lg && lg !== lang) return setLang(lg);
    if (cl) return setLang(cl);
    if (th) return setTheme(th);
    if (!canT) return;
    if (a === "sleep") return openConfirm(["mac_sleep_display", "qt", "qs", (d) => qD(d, () => runAct(0))]);
    if (a === "lock") return openConfirm(["mac_lock", "k6", "ql", (d) => qD(d, () => runAct(1))]);
    if (a === "las") return queueCfg({ [K_LAS]: (cur?.[K_SETT]?.[K_LAS] ?? cur?.[K_SETT]?.lock_auto_sleep) === false });
    if (a === "auto") { autoEnabled = !autoEnabled; host.onAutoToggle?.(autoEnabled); return; }
    if (a === "guard") {
      const g = gOff(cur);
      return openConfirm(["mac_guard", g ? "ge" : "gd", "qg", (d) => queueCfg(d ? { [K_GE]: g, [K_DC]: d } : { [K_GE]: g })]);
    }
    if (a === "jauto") {
      const jo = (cur?.[K_SETT]?.maxJobsOverride ?? 0) > 0;
      const tot = num(cur?.[K_CT]?.total, 8), jobs = num(cur?.[K_POL]?.maxJobs, tot);
      return queueCfg({ maxJobsOverride: jo ? 0 : M.max(1, M.min(tot, jobs)) });
    }
    const bs = da(b, "bs"), br = da(b, "br"), js = da(b, "js"), dm = da(b, "m"), ac = da(b, "ac"), tc = da(b, "tc");
    if (bs !== null || br !== null) { const curB = effB(cur) ?? 20; return requestBrightness(bs !== null ? clampPercent(curB + +bs) : +br!, true, curB); }
    if (js !== null) { const tot = num(cur?.[K_CT]?.total, 8); return queueCfg({ maxJobsOverride: M.max(1, M.min(tot, num(cur?.[K_POL]?.maxJobs, tot) + +js)) }); }
    if (dm) return queueCfg({ modeOverride: dm });
    if (ac) return queueCfg({ acClosedProfile: ac });
    if (tc !== null) return queueCfg({ thermalBrightCapPct: +tc });
    for (const [, at, , key, isN] of CFG) if (key) { const v = da(b, at); if (v !== null) return queueCfg({ [key]: isN ? +v : v } as Partial<SettingsState>); }
  };

  const handleBrightPtr = (trk: HTMLElement, x: number): void => {
    const p = pctPtr(trk, x);
    p === 0 && dragStartB > 0 && (host.confirmAction || !dismissedSet.has("mac_brightness_zero")) ? ((optB = 0), patchBright(0, canT, true)) : void setB(p, false);
  };
  const onPtrDown = (e: PointerEvent): void => {
    if (e.button && e.button !== 0) return;
    const trk = cS(e, `#${K_BT}`) || (embedded ? cS(e, `[data-mc="${K_BT}"]`) : null);
    if (!trk || ga(trk, AD) === "true") return;
    drag = true; dragStartB = effB(cur) ?? 20; sda(trk, "drag", "true"); trk.setPointerCapture?.(e.pointerId);
    handleBrightPtr(trk, e.clientX);
  };
  const onPtrMove = (e: PointerEvent): void => { const trk = drag ? $(K_BT) : null; if (trk) handleBrightPtr(trk, e.clientX); };
  const endDrag = (e?: PointerEvent): void => {
    if (!drag) return;
    drag = false;
    const trk = $(K_BT);
    trk?.removeAttribute("data-drag");
    trk && e?.clientX != null ? requestBrightness(pctPtr(trk, e.clientX), true, dragStartB) : void bCtrl.flush();
    if (defr && cur) patchAll(cur);
  };
  const onPtrCancel = (): void => endDrag();
  const onKeyDown = (e: KeyboardEvent): void => {
    if (e.key === "Escape") {
      if (activeConfirm) { closeConfirm(false); e[K_PD](); return; }
      if (cfgO) { cfgO = false; patchChrome(); $("cfg-btn")?.focus(); e[K_PD](); }
      else { const dt = $("diag-tray") as HTMLDetailsElement | null; if (dt?.open) { dt.open = false; dt.querySelector("summary")?.focus(); e[K_PD](); } }
      return;
    }
    const trk = $(K_BT);
    if (e.target && e.target === trk) {
      if (ga(e.target as Element, AD) === "true") return;
      const c = effB(cur) ?? 20, s = e.shiftKey ? 10 : 1;
      const d = ({ [AR]: s, ArrowUp: s, [AL]: -s, ArrowDown: -s, PageUp: 10, PageDown: -10, Home: -c, End: 100 - c } as Record<string, number | undefined>)[e.key];
      if (d !== undefined) { e[K_PD](); requestBrightness(clampPercent(c + d), false, c); }
      return;
    }
    const dir = e.key === AR ? 1 : e.key === AL ? -1 : 0;
    if (!dir || !canT) return;
    for (const [at, list, act] of [["m", MD, (n: string | number) => queueCfg({ modeOverride: "" + n })], ["br", PR, (n: string | number) => requestBrightness(+n, true, effB(cur) ?? 20)]] as const) {
      const el = cS(e, `[data-${at}]`);
      if (el) {
        e[K_PD]();
        const raw = da(el, at) ?? "", idx = (list as readonly (string | number)[]).indexOf(at === "br" ? +raw : raw);
        const n = list[(M.max(0, idx) + dir + 5) % 5];
        act(n); q1(`[data-${at}="${n}"]`)?.focus();
        return;
      }
    }
  };

  mountDom();
  patchI18n();
  on(scopeEl, "click", onClick);
  on(scopeEl, "pointerdown", onPtrDown);
  on(scopeEl, "pointermove", onPtrMove);
  on(scopeEl, "keydown", onKeyDown);
  if (win) { on(win, "pointerup", endDrag); on(win, "pointercancel", onPtrCancel); }

  if (cur) { syncSnap(cur); patchAll(cur); }
  else showEmpty([undefined, "r1"]);

  return {
    update(state: MacViewState): void {
      if (destroyed) return;
      canT = state.canCallTools;
      if (state.themePref) themePref = state.themePref;
      if (state.lang && state.lang !== lang) { lang = state.lang; patchI18n(); }
      if (state.snapshot === null && state.loadingInitial !== false) {
        cur = conf = null;
        showEmpty([undefined, "r1"]);
      } else if (state.snapshot && !state.snapshot[K_UCH]) {
        applyData(state.snapshot);
      }
      if (cur) patchAll(cur);
      else patchChrome();
    },
    applyToolSnapshot(sc: PanelSnapshot, wasPoll = false): void {
      if (destroyed) return;
      pollSeq++;
      const prev = hash, had = !!cur;
      onOk(); applyData(sc); loading = false;
      if (had && (sc[K_UCH] || (sc.hash && sc.hash === prev))) patchChrome();
      else if (cur) patchAll(cur);
      void wasPoll;
    },
    setLoading(b: boolean, resetSwipe = false): void {
      loading = b;
      if (resetSwipe) { ct(busyT); busyT = b ? st(() => { if (loading) { spin = true; patchChrome(); } }, 150) : null; if (!b) spin = false; }
      patchChrome();
    },
    setBannerError(spec: ErrSpec | null): void { bnrE = spec; bnrX = false; if (rawS === "bnr") rawS = ""; cur ? patchAll(cur) : patchBnr(); },
    showEmpty,
    setOffline(v: boolean): void { off = v; if (v) bnrX = false; patchDot(); patchBnr(); },
    setPollerMetrics(m: PollerMetrics): void { netM = m; autoEnabled = m.enabled; patchChrome(); },
    syncHostLocale(loc: string | null | undefined): void {
      if (!loc || loc === hostLoc) return;
      hostLoc = loc;
      if (!cur?.[K_SETT]?.lang) {
        const n = resolvePanelLang({ hostLocale: hostLoc, bootLocale: cur?.locale });
        if (n !== lang) { lang = n; patchI18n(); applyLang(); }
      }
    },
    syncFromSettings(snap: PanelSnapshot): void { syncSnap(snap); },
    isBusy: () => syncing || bSync || sleeping || locking || drag || inF,
    nextPollSeq: () => ++pollSeq,
    curPollSeq: () => pollSeq,
    getSnapshot: () => cur,
    getHash: () => hash,
    getThemeState: () => ({ themePref, themeLocked, savedHostTheme: savedHT }),
    destroy(): void {
      if (destroyed) return;
      destroyed = true;
      pend = null; syncing = false;
      ct(busyT); ct(fbT); ct(cfgT); ct(cpT); bCtrl.destroy();
      offEv(scopeEl, "click", onClick);
      offEv(scopeEl, "pointerdown", onPtrDown);
      offEv(scopeEl, "pointermove", onPtrMove);
      offEv(scopeEl, "keydown", onKeyDown);
      if (win) { offEv(win, "pointerup", endDrag); offEv(win, "pointercancel", onPtrCancel); }
      if (embedded) root.replaceChildren?.();
    },
  };
}
