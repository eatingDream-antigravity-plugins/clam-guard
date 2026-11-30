// Strict single-flight RTT-adaptive polling (foreground + background) & reveal refresh.
export const POLL_INTERVAL_FAST_MS = 3e3;
export const POLL_INTERVAL_MED_MS = 5e3;
export const POLL_INTERVAL_SLOW_MS = 1e4;
export const POLL_INTERVAL_ULTRA_SLOW_MS = 2e4;
export const BG_POLL_INTERVAL_FAST_MS = 6e3;
export const BG_POLL_INTERVAL_MED_MS = 1e4;
export const BG_POLL_INTERVAL_SLOW_MS = 18e3;
export const BG_POLL_INTERVAL_ULTRA_SLOW_MS = 3e4;
export const POLL_INTERVAL_MAX_BACKOFF_MS = 12e4;
export const RTT_MED_THRESHOLD_MS = 150;
export const RTT_HIGH_THRESHOLD_MS = 350;
export const RTT_VERY_HIGH_THRESHOLD_MS = 800;
export const REVEAL_THROTTLE_MS = 250;
export const POINTER_STALE_MS = 900;

const NOOP = (): void => {}, RN = (): Promise<null> => Promise.resolve(null), M = Math;
const mr = (x: unknown): number => M.max(0, M.round(+(x as number) || 0));

export interface AdaptiveIntervalOptions {
  rttMs?: number; consecutiveErrors?: number; hidden?: boolean; fgOverrideMs?: number; bgOverrideMs?: number;
}

export function computeAdaptiveIntervalMs({ rttMs = 0, consecutiveErrors = 0, hidden = false, fgOverrideMs = 0, bgOverrideMs = 0 }: AdaptiveIntervalOptions = {}): number {
  const r = +rttMs > 0 ? +rttMs : 0, ov = hidden ? bgOverrideMs : fgOverrideMs;
  const tier = (hidden
    ? [BG_POLL_INTERVAL_FAST_MS, BG_POLL_INTERVAL_MED_MS, BG_POLL_INTERVAL_SLOW_MS, BG_POLL_INTERVAL_ULTRA_SLOW_MS]
    : [POLL_INTERVAL_FAST_MS, POLL_INTERVAL_MED_MS, POLL_INTERVAL_SLOW_MS, POLL_INTERVAL_ULTRA_SLOW_MS]
  )[r > RTT_VERY_HIGH_THRESHOLD_MS ? 3 : r > RTT_HIGH_THRESHOLD_MS ? 2 : r > RTT_MED_THRESHOLD_MS ? 1 : 0];
  const b = M.max(ov > 0 ? ov : tier, M.min(15e3, mr(r * 3))), e = M.max(0, M.floor(+consecutiveErrors || 0));
  return e ? M.min(POLL_INTERVAL_MAX_BACKOFF_MS, b * (1 << M.min(e, 4))) : b;
}

export interface PollerFetchResult { unchanged?: boolean; serverMs?: number; }
export interface PollerMetrics {
  enabled: boolean; inFlight: boolean; inBackground: boolean; pausedHidden: boolean;
  lastTotalMs: number | null; lastServerMs: number | null; lastNetRttMs: number | null; ewmaRttMs: number | null;
  consecutiveErrors: number; currentIntervalMs: number; lastSuccessTs: number; unchangedHits: number;
}
export interface AdaptivePollerOptions<TRes extends PollerFetchResult = PollerFetchResult, TTimer = ReturnType<typeof setTimeout>> {
  fetcher: (opts: { force: boolean; reason: string }) => Promise<TRes | null>;
  rpcGate?: HostRpcGate;
  defaultEnabled?: boolean; pauseWhenHidden?: boolean; isHidden?: () => boolean;
  shouldSkipBackgroundPoll?: () => boolean; onMetrics?: (metrics: PollerMetrics) => void;
  now?: () => number; perfNow?: () => number;
  setTimer?: (fn: () => void, ms: number) => TTimer; clearTimer?: (id: TTimer) => void;
  revealThrottleMs?: number;
}
export interface AdaptivePoller<TRes extends PollerFetchResult = PollerFetchResult> {
  trigger(opts?: { force?: boolean; reason?: string }): Promise<TRes | null>;
  forceNow(reason?: string): Promise<TRes | null>;
  getMetrics(): PollerMetrics;
  isStale(maxAgeMs?: number): boolean;
  setEnabled(next: boolean): boolean;
  setIntervals(opts?: { fgSec?: number; bgSec?: number }): void;
  handleVisibilityChange(overrideHidden?: boolean): Promise<TRes | null> | void;
  recordExternalRpc(opts?: { totalMs?: number; serverMs?: number; markSuccess?: boolean }): void;
  markInitialBoot(ts?: number): void;
  destroy(): void;
}

export function createAdaptivePoller<TRes extends PollerFetchResult = PollerFetchResult, TTimer = ReturnType<typeof setTimeout>>({
  fetcher, rpcGate, defaultEnabled = true, pauseWhenHidden = false,
  isHidden = () => typeof document < "u" && !!document.hidden,
  shouldSkipBackgroundPoll = () => false, onMetrics = NOOP,
  now = () => Date.now(), perfNow = () => (typeof performance < "u" ? performance.now() : Date.now()),
  setTimer = (f, m) => setTimeout(f, m) as never,
  clearTimer = (i) => clearTimeout(i as never),
  revealThrottleMs = REVEAL_THROTTLE_MS,
}: AdaptivePollerOptions<TRes, TTimer>): AdaptivePoller<TRes> {
  let en = !!defaultEnabled, dead = false, inF: Promise<TRes | null> | null = null, started = false, pendF = false, qd = false, tid: TTimer | null = null;
  let lt: number | null = null, ls: number | null = null, ln: number | null = null, ew: number | null = null;
  let err = 0, fgO = 0, bgO = 0, bgP = !!pauseWhenHidden, bg = !!isHidden(), ms = computeAdaptiveIntervalMs({ hidden: bg }), okT = 0, frT = -Infinity, uh = 0;

  const bp = (): boolean => bg && bgP;
  const getMetrics = (): PollerMetrics => ({
    enabled: en, inFlight: !!inF, inBackground: bg, pausedHidden: bp(),
    lastTotalMs: lt, lastServerMs: ls, lastNetRttMs: ln, ewmaRttMs: ew,
    consecutiveErrors: err, currentIntervalMs: ms, lastSuccessTs: okT, unchangedHits: uh,
  });
  const emit = (): void => onMetrics(getMetrics());
  const cancel = (): void => { if (tid !== null) { clearTimer(tid); tid = null; } };
  const rec = (ov?: boolean): void => {
    bg = ov !== undefined ? !!ov : !!isHidden();
    ms = computeAdaptiveIntervalMs({ rttMs: ew ?? 0, consecutiveErrors: err, hidden: bg, fgOverrideMs: fgO, bgOverrideMs: bgO });
  };
  const smp = (t: number, s = 0): void => {
    lt = mr(t); ls = mr(s); ln = M.max(0, lt - ls);
    ew = ew === null ? ln : M.round(ew * 0.65 + ln * 0.35); rec();
  };
  const sched = (): void => {
    cancel(); if (dead || !en) return; rec(); if (bp()) return;
    tid = setTimer(() => {
      tid = null;
      if (dead || !en || bp()) return emit();
      shouldSkipBackgroundPoll() ? sched() : void trigger({ force: false, reason: "poll" }).catch(NOOP);
    }, ms);
  };
  function trigger({ force = false, reason = "manual" }: { force?: boolean; reason?: string } = {}): Promise<TRes | null> {
    if (dead) return RN();
    if (reason === "poll" && (!en || bp())) { emit(); return RN(); }
    if (inF) { if (force) started ? (qd = true) : (pendF = true); return inF; }
    cancel();
    pendF = !!force; started = false;
    inF = (async (): Promise<TRes | null> => {
      let t0 = perfNow();
      try {
        const exec = (): Promise<TRes | null> => {
          if (dead) return RN();
          started = true; t0 = perfNow();
          return fetcher({ force: pendF, reason });
        };
        const r = await (rpcGate ? rpcGate.runPoll(exec) : exec());
        if (dead) return null;
        err = 0; okT = now(); if (r?.unchanged) uh++;
        smp(perfNow() - t0, r?.serverMs);
        return r;
      } catch (e) { if (!dead) { err++; rec(); } throw e; }
      finally {
        inF = null; started = false;
        if (!dead) {
          rec(); emit();
          qd ? ((qd = false), void trigger({ force: true, reason: "queued" }).catch(NOOP)) : en && sched();
        }
      }
    })();
    emit(); return inF;
  }
  const rst = (): void => { cancel(); rec(); if (en && !inF) sched(); emit(); };

  return {
    trigger, getMetrics,
    forceNow(reason = "reveal"): Promise<TRes | null> {
      if (dead) return RN();
      const t = now();
      return t - frT < revealThrottleMs ? inF || RN() : ((frT = t), trigger({ force: true, reason }));
    },
    isStale: (a = POINTER_STALE_MS): boolean => !okT || now() - okT > a,
    setEnabled(n: boolean): boolean { en = !!n; rst(); return en; },
    setIntervals({ fgSec = 0, bgSec = 0 }: { fgSec?: number; bgSec?: number } = {}): void {
      const f = +fgSec > 0 ? mr(+fgSec * 1e3) : 0, p = +bgSec < 0 || (!!pauseWhenHidden && +bgSec <= 0), b = !p && +bgSec > 0 ? mr(+bgSec * 1e3) : 0;
      if (f !== fgO || b !== bgO || p !== bgP) { fgO = f; bgO = b; bgP = p; rst(); }
    },
    handleVisibilityChange(ov?: boolean): Promise<TRes | null> | void {
      if (dead) return;
      bg = ov !== undefined ? !!ov : !!isHidden();
      if (!bg) { err = 0; ew = null; rec(false); frT = now(); return trigger({ force: true, reason: "visibility" }).catch(RN); }
      rec(true); if (en && !inF) sched(); emit();
    },
    recordExternalRpc({ totalMs = 0, serverMs = 0, markSuccess = true }: { totalMs?: number; serverMs?: number; markSuccess?: boolean } = {}): void {
      if (dead) return;
      if (markSuccess) { err = 0; okT = now(); }
      smp(totalMs, serverMs); emit();
    },
    markInitialBoot(ts = now()): void { if (!okT) okT = ts; rec(); if (en && !inF && tid === null) sched(); emit(); },
    destroy(): void { dead = true; en = qd = false; cancel(); },
  };
}

export interface RevealEventTargetLike {
  addEventListener?(type: string, listener: () => void, options?: boolean | AddEventListenerOptions): void;
  removeEventListener?(type: string, listener: () => void): void;
}
export interface RevealDocLike extends RevealEventTargetLike { hidden?: boolean; documentElement?: RevealElementLike | null; }
export interface RevealElementLike extends RevealEventTargetLike { getBoundingClientRect?(): { width: number; height: number }; }
export interface RevealObserverLike { observe(target: RevealElementLike): void; disconnect(): void; }
export type RevealResizeObserverCtor = new (cb: (e: ReadonlyArray<{ contentRect?: { width: number; height: number } }>) => void) => RevealObserverLike;
export type RevealIntersectionObserverCtor = new (cb: (e: ReadonlyArray<{ isIntersecting?: boolean }>) => void, o?: { threshold?: number }) => RevealObserverLike;
export interface AttachRevealRefreshOptions {
  doc?: RevealDocLike | null; win?: RevealEventTargetLike | null; target?: RevealElementLike | null;
  poller?: { forceNow(r?: string): Promise<unknown>; handleVisibilityChange(ov?: boolean): unknown; isStale(m?: number): boolean } | null;
  onReveal?: (reason: string) => unknown;
  ResizeObserverCtor?: RevealResizeObserverCtor | null; IntersectionObserverCtor?: RevealIntersectionObserverCtor | null;
  stalePointerMs?: number;
}

export function attachRevealRefresh({
  doc = typeof document < "u" ? document : null, win = typeof window < "u" ? window : null, target = doc?.documentElement || null,
  poller, onReveal = (r) => poller?.forceNow?.(r)?.catch?.(NOOP),
  ResizeObserverCtor = typeof ResizeObserver < "u" ? (ResizeObserver as unknown as RevealResizeObserverCtor) : null,
  IntersectionObserverCtor = typeof IntersectionObserver < "u" ? (IntersectionObserver as unknown as RevealIntersectionObserverCtor) : null,
  stalePointerMs = POINTER_STALE_MS,
}: AttachRevealRefreshOptions = {}): () => void {
  const offs: Array<() => void> = [], K_ON = "addEventListener", K_OFF = "removeEventListener", K_GB = "getBoundingClientRect";
  const ob = <T>(C: (new (cb: (e: readonly T[]) => void, o?: { threshold: number }) => RevealObserverLike) | null | undefined, fn: (e?: T) => void, o?: { threshold: number }): void => {
    if (C && target) { const i = new C((es) => fn(es?.[es.length - 1]), o); i.observe(target); offs.push(() => i.disconnect()); }
  };
  const r0 = target?.[K_GB]?.();
  let col = !!r0 && (r0.width <= 0 || r0.height <= 0), v = typeof doc?.hidden === "boolean" && !doc.hidden;
  ob(ResizeObserverCtor, (e) => { const rc = e?.contentRect || target?.[K_GB]?.(); if (rc) { const c = rc.width <= 0 || rc.height <= 0; if (col && !c) onReveal?.("resize"); col = c; } });
  ob(IntersectionObserverCtor, (e) => { if (e) { const n = !!e.isIntersecting; if (!v && n) onReveal?.("intersection"); v = n; } }, { threshold: 0 });
  for (const [o, ev, fn, op] of [
    [doc, "visibilitychange", () => poller?.handleVisibilityChange?.(doc?.hidden)],
    [win, "focus", () => onReveal?.("focus")],
    [win, "pageshow", () => onReveal?.("pageshow")],
    [target, "pointerenter", () => (!poller?.isStale || poller.isStale(stalePointerMs)) && onReveal?.("pointerenter"), { passive: true }],
  ] as const) if (o?.[K_ON]) { o[K_ON](ev, fn, op); offs.push(() => o[K_OFF]?.(ev, fn)); }
  return (): void => { while (offs.length) try { offs.pop()?.(); } catch {} };
}

export interface HostRpcGate {
  runAction<T>(fn: () => Promise<T>): Promise<T>;
  runPoll<T>(fn: () => Promise<T>): Promise<T>;
  isBusy(): boolean;
  inFlightCount(): number;
}

export function createHostRpcGate(): HostRpcGate {
  let b = false, n = 0;
  const aq: Array<() => void> = [], pq: Array<() => void> = [];
  const run = async <T>(act: boolean, fn: () => Promise<T>): Promise<T> => {
    if (b) await new Promise<void>((r) => (act ? aq : pq).push(r));
    else b = true;
    n++;
    try { return await fn(); }
    finally { n--; const nx = aq.shift() ?? pq.shift(); nx ? nx() : (b = false); }
  };
  return { runAction: (fn) => run(true, fn), runPoll: (fn) => run(false, fn), isBusy: () => b, inFlightCount: () => n };
}
