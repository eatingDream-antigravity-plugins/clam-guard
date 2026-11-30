// Standalone Clam Guard panel wrapper owning BridgeApp, localStorage SWR, and adaptive polling.
import { App } from "./kit/bridge.ts";
import type { HostContext, ThemePreference, ToolCallResult } from "./kit/bridge.ts";
import { attachRevealRefresh, createAdaptivePoller, createHostRpcGate } from "./polling.ts";
import { resolvePanelLang } from "./model.ts";
import type { PanelLang, PanelSnapshot, SettingsState } from "./model.ts";
import { mountMacView } from "./mac-view.ts";

interface CachedSnap { v: 1; savedAt: number; data: PanelSnapshot; }
const doc = document, docEl = doc.documentElement, root = doc.getElementById("app") as HTMLElement;
const FIN = Number.isFinite, ARR = Array.isArray, NOOP = (): void => {};
const LKEY = "mac-clamshell-lang", SKEY = "mac-clamshell-snap", DKEY = "mac-clamshell-dismissed";

const boot: PanelSnapshot | null =
  typeof window < "u" ? (window as Window & { __MAC_CLAMSHELL_BOOT__?: PanelSnapshot | null }).__MAC_CLAMSHELL_BOOT__ || null : null;

const lsG = (k: string): string | null => { try { return typeof localStorage < "u" ? localStorage.getItem(k) : null; } catch { return null; } };
const lsS = (k: string, v: string | null): void => { try { if (typeof localStorage < "u") v === null ? localStorage.removeItem(k) : localStorage.setItem(k, v); } catch {} };
const storeL = (v?: string | null): string | null => (v === undefined ? lsG(LKEY) : (lsS(LKEY, v), v));
const lsJson = (k: string, v?: unknown): unknown => {
  if (v !== undefined) { lsS(k, JSON.stringify(v)); return v; }
  try { const r = lsG(k); return r ? JSON.parse(r) : null; } catch { return null; }
};

const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !ARR(v);
const loadSnap = (): CachedSnap | null => {
  const p = lsJson(SKEY) as Partial<CachedSnap> | null, d = p?.data as PanelSnapshot | undefined;
  return isObj(p) && p.v === 1 && typeof p.savedAt === "number" && FIN(p.savedAt) && isObj(d) &&
    isObj(d.host) && isObj(d.settings) && isObj(d.policy) && isObj(d.display) &&
    (d.cpuTopology === undefined || isObj(d.cpuTopology)) && (d.host.memory === undefined || isObj(d.host.memory))
    ? (p as CachedSnap) : null;
};
const saveSnap = (s: PanelSnapshot | null): void => {
  if (!s || s.unchanged) return;
  const { brightnessAction: _, paths, ...rest } = s as PanelSnapshot & { paths?: { settingsPath?: string; binaryPath?: string } };
  lsJson(SKEY, { v: 1, savedAt: Date.now(), data: paths?.settingsPath ? { ...rest, paths: { settingsPath: paths.settingsPath } } : rest });
};

const cachedSnap = loadSnap();
const snapNewer = (c: PanelSnapshot, b: PanelSnapshot): boolean => {
  const c0 = c.timestamp ? Date.parse(c.timestamp) : NaN, b0 = b.timestamp ? Date.parse(b.timestamp) : NaN;
  return !FIN(c0) || !FIN(b0) || c0 >= b0;
};
const useCached = !!cachedSnap && (!boot || (cachedSnap.savedAt > (boot.bootTs ?? 0) && snapNewer(cachedSnap.data, boot)));
const initSnap: PanelSnapshot | null = useCached ? cachedSnap.data : boot;
const rawD = lsJson(DKEY);
const initDismissed = ARR(rawD) ? rawD.filter((x): x is string => typeof x === "string" && !!x) : [];
const initLang: PanelLang = resolvePanelLang({
  saved: storeL(), settingsLang: initSnap?.settings?.lang,
  navLang: typeof navigator < "u" ? navigator.language : null, bootLocale: initSnap?.locale,
});
const parseTh = (v: unknown): ThemePreference => (v === "light" || v === "dark" ? v : "system");
const initTheme: ThemePreference = parseTh(initSnap?.settings?.theme);
const initSavedHT: "light" | "dark" = (initSnap?.settings?.lastHostTheme ?? initSnap?.settings?.last_host_theme) === "light" ? "light" : "dark";

const TOOL_MAP = {
  configure: "clamshell_configure",
  set_brightness: "clamshell_set_brightness",
  lock_screen: "clamshell_lock_screen",
  sleep_display: "clamshell_sleep_display",
} as const;

const app = App({ name: "Clam Guard", version: doc.querySelector?.('meta[name="app-version"]')?.getAttribute("content") || "1.6.9" }, {});
app.setThemePreference?.(initTheme);

const rpcGate = createHostRpcGate();
const callActionRpc = <T = ToolCallResult>(name: string, args: Record<string, unknown>): Promise<T> =>
  rpcGate.runAction(() =>
    canT ? app.callServerTool<T>({ name, arguments: args }) : Promise.reject(new Error("Host tools are unavailable"))
  );
let canT = false, autoW = true, fails = 0, obsHT: "light" | "dark" | null = null, savedHT = initSavedHT;

const poller = createAdaptivePoller<PanelSnapshot>({
  rpcGate,
  defaultEnabled: false,
  pauseWhenHidden: true,
  shouldSkipBackgroundPoll: () => !canT || rpcGate.isBusy() || view.isBusy(),
  onMetrics: (m) => view.setPollerMetrics(m),
  fetcher: async ({ force, reason }) => {
    if (!canT) return null;
    const seq = view.nextPollSeq();
    if (force) view.setLoading(true, true);
    try {
      const h = view.getHash();
      const res = await app.callServerTool({
        name: "clamshell_refresh",
        arguments: { force: !!force, ...(force ? { fresh: true } : {}), ...(h ? { ifHash: h } : {}) },
      });
      if (seq !== view.curPollSeq()) return null;
      const sc = res?.structuredContent as (PanelSnapshot & { errorKind?: string; errorDetail?: string }) | undefined;
      if (res?.isError || !sc) {
        const err = new Error((ARR(res?.content) ? (res.content[0] as { text?: string } | undefined)?.text : "") || "RPC error") as Error & { errorKind?: string; errorDetail?: string };
        if (sc?.errorKind) err.errorKind = sc.errorKind;
        if (sc?.errorDetail) err.errorDetail = sc.errorDetail;
        throw err;
      }
      fails = 0;
      const s = sc.settings;
      if (s) poller.setIntervals({ fgSec: s.pollIntervalSec || 0, bgSec: s.bgPollIntervalSec || 0 });
      view.applyToolSnapshot(sc, true);
      return sc;
    } catch (err) {
      if (seq !== view.curPollSeq()) return null;
      if (reason === "poll" && ++fails >= 3) view.setOffline(true);
      const raw = err instanceof Error ? err.message : "" + (err || "");
      const o = err && typeof err === "object" ? (err as { errorKind?: string; errorDetail?: string }) : null;
      const sp = o?.errorKind ? [o.errorKind, "", o.errorDetail || raw] as const : ["e0", "", raw] as const;
      if (!view.getSnapshot()) view.showEmpty([sp, "", 1]);
      else if (reason === "manual") view.setBannerError(sp);
      throw err;
    } finally {
      if (force) view.setLoading(false, true);
    }
  },
});

const refreshNow = (force = true): Promise<PanelSnapshot | null> =>
  canT ? poller.trigger({ force, reason: force ? "manual" : "poll" }).catch(() => null) : Promise.resolve(null);

const view = mountMacView(root, {
  doc,
  win: typeof window < "u" ? window : undefined,
  embedded: false,
  rpcGate,
  callTool: async (tool, args) => {
    const res = (await app.callServerTool({ name: TOOL_MAP[tool], arguments: args })) as ToolCallResult & {
      isError?: boolean;
      content?: Array<{ text?: string }>;
      structuredContent?: PanelSnapshot & { errorKind?: string; errorDetail?: string };
    };
    const sc = res?.structuredContent;
    if (!res?.isError && sc?.settings) {
      poller.setIntervals({ fgSec: sc.settings.pollIntervalSec || 0, bgSec: sc.settings.bgPollIntervalSec || 0 });
    }
    return {
      ok: !res?.isError && !!sc,
      isError: !!res?.isError,
      text: ARR(res?.content) ? res.content[0]?.text : undefined,
      structuredContent: sc,
      errorKind: sc?.errorKind,
      errorDetail: sc?.errorDetail,
    };
  },
  requestRefresh: (fresh = true) => refreshNow(fresh),
  reconnectHost: () => connectHost(true),
  isBridgeConnected: () => app.isConnected(),
  onLangChange: (ch) => storeL(ch === "auto" ? null : ch),
  onThemeChange: (nt) => app.setThemePreference?.(nt),
  onAutoToggle: (en) => { autoW = en; poller.setEnabled(en); },
  onSaveSnapshot: saveSnap,
  onSaveDismissed: (list) => lsJson(DKEY, list),
  initialDismissed: initDismissed,
  initialLang: initLang,
  initialTheme: initTheme,
  savedHostTheme: initSavedHT,
  initialSnapshot: initSnap,
  bootStale: !!boot?.stale,
  usedCache: useCached,
});

if (initSnap && boot && !useCached) saveSnap(boot);
if (initSnap?.settings) {
  poller.setIntervals({ fgSec: initSnap.settings.pollIntervalSec || 0, bgSec: initSnap.settings.bgPollIntervalSec || 0 });
}

const detach = attachRevealRefresh({ doc, win: window, target: docEl, poller, onReveal: (r) => canT && poller.forceNow(r).catch(NOOP) });

app.onhostthemechanged = (ht) => {
  obsHT = ht;
  if (canT && ht !== savedHT) {
    savedHT = ht;
    void callActionRpc("clamshell_configure", { lastHostTheme: ht }).catch(NOOP);
  }
};
app.ontoolinput = () => { if (!view.getSnapshot()) view.showEmpty([undefined, "r1"]); };
app.ontoolresult = (r) => {
  const sc = r?.structuredContent as PanelSnapshot | undefined;
  if (!sc || typeof sc !== "object" || (!sc.unchanged && !sc.policy && !sc.host)) return;
  if (sc.settings) poller.setIntervals({ fgSec: sc.settings.pollIntervalSec || 0, bgSec: sc.settings.bgPollIntervalSec || 0 });
  view.applyToolSnapshot(sc);
  if (canT) poller.markInitialBoot();
};
app.onhostcontextchanged = (ctx: HostContext) => {
  view.syncHostLocale(typeof ctx?.locale === "string" ? ctx.locale : null);
  if (canT && (ctx?.containerDimensions || ctx?.displayMode) && !view.isBusy()) void poller.forceNow("host-context").catch(NOOP);
};
app.onteardown = () => { canT = false; detach(); poller.destroy(); view.destroy(); return {}; };

async function connectHost(manual = false): Promise<void> {
  try {
    await app.connect();
    canT = app.hasServerTools();
    const ht = app.getResolvedHostTheme?.() || obsHT;
    const th = view.getThemeState();
    if (canT) {
      const ip: Partial<SettingsState> = {};
      if (ht && ht !== savedHT) { savedHT = ht; ip.lastHostTheme = ht; }
      if (th.themeLocked && th.themePref !== parseTh(view.getSnapshot()?.settings?.theme)) ip.theme = th.themePref;
      if (ip.lastHostTheme || ip.theme) void callActionRpc("clamshell_configure", ip).catch(NOOP);
    }
    const ctxLoc = app.getHostContext()?.locale;
    view.syncHostLocale(typeof ctxLoc === "string" ? ctxLoc : null);
    const snap = view.getSnapshot();
    view.update({ canCallTools: canT, snapshot: snap, themePref: th.themePref });
    const hasBT = FIN(boot?.bootTs);
    if (canT) {
      if (autoW) poller.setEnabled(true);
      if (snap) poller.markInitialBoot(!useCached && hasBT ? boot!.bootTs : undefined);
      const freshBoot = !useCached && !boot?.stale && hasBT && Date.now() - boot!.bootTs! < 2500;
      if (manual) await refreshNow(true);
      else if (!freshBoot && (useCached || boot?.stale || hasBT)) void poller.trigger({ force: false, reason: "swr" }).catch(NOOP);
      else if (!snap) setTimeout(() => { if (!view.getSnapshot()) void refreshNow(true); }, 150);
    } else poller.setEnabled(false);
  } catch (e) {
    canT = false; poller.setEnabled(false);
    view.setLoading(false, true);
    const raw = e instanceof Error ? e.message : "" + (e || "");
    if (!view.getSnapshot()) view.showEmpty([["", raw, raw], "", 1]);
    else view.setBannerError(["b0", "", raw]);
  }
}

void connectHost(false);
