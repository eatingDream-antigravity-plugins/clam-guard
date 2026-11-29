// Pure locale, i18n, duration, policy, guard, fan ownership, and error helpers.
const SYS = "System (macOS)", MAN = "Manual (SMC)", UNK = "Unknown", M = Math, FIN = Number.isFinite;

export type PanelLang = "en" | "zh-CN";
export type BadgeKind = "ok" | "wn" | "er" | "in" | "ac" | "t3";

export interface SettingsState {
  modeOverride?: string; maxJobsOverride?: number; guardEnabled?: boolean; lockAutoSleep?: boolean; lock_auto_sleep?: boolean;
  acClosedProfile?: string; thermalBrightCapPct?: number; pollIntervalSec?: number; bgPollIntervalSec?: number;
  lang?: string | null; dismissedConfirms?: string[]; dismissed_confirms?: string[]; theme?: string; lastHostTheme?: string; last_host_theme?: string;
}
export interface PolicyState { profile?: string; autoProfile?: string; modeSource?: string; maxJobs?: number; niceLevel?: number; jobsOverridden?: boolean; }
export interface DisplayState { available?: boolean; percent?: number; savedPercent?: number; asleep?: boolean; confirmedAsleep?: boolean; internalOffline?: boolean; }
export interface FanEntry { id?: number; label?: string; rpm?: number; manual?: boolean; }
export interface FanState {
  status?: string; fans?: FanEntry[]; smcMode?: string; controller?: string; externalManagers?: string[]; detectedMonitors?: string[];
  ownershipMode?: string; readOnly?: boolean; sampledAtMs?: number; stale?: boolean; note?: string;
}
export interface HostMemory { usedGb?: number; totalGb?: number; compressedGb?: number; usedPct?: number; }
export interface HostInfo { hostname?: string; chip?: string; macosVersion?: string; uptimeSeconds?: number; loadAvg?: number[]; memory?: HostMemory; }
export interface CpuTopology { total?: number; performanceCores?: number; efficiencyCores?: number; }
export interface PanelSnapshot {
  timestamp?: string; locale?: string; lidState?: string; clamshellCausesSleep?: string; powerSource?: string; batteryPct?: number | null;
  thermalState?: string; thermalPressure?: string; temperatureC?: number | null; temperature_c?: number | null;
  screenLocked?: boolean | null; screen_locked?: boolean | null; displayAsleep?: boolean | null; display_asleep?: boolean | null;
  lowPowerMode?: string | number; cpuSpeedLimitPct?: number | null; degraded?: boolean; stale?: boolean; unchanged?: boolean;
  bootTs?: number; hash?: string; serverMs?: number; guardStatus?: string; settingsError?: string | boolean | null;
  paths?: { settingsPath?: string }; displayGuard?: { thermalCapped?: boolean; preThermalBrightness?: number | null };
  brightnessAction?: { mode?: string; savedPercent?: number; percent?: number };
  cpuTopology?: CpuTopology; host?: HostInfo; settings?: SettingsState; policy?: PolicyState;
  profileJobs?: Record<string, number | undefined>; envVars?: Record<string, string>; display?: DisplayState; fan?: FanState;
}
export interface FanDescription {
  status: string; rpmText: string; showController: boolean; controller: string;
  badgeText: string; badgeKind: "in" | "wn"; tooltip: string; caption: string;
}

const RAW =
  "k0|Lid State|机盖状态;k1|Display Power|屏幕电源;klk|Screen Lock|锁屏状态;k2|Temperature|温度;k3|Power|电源与电池;k4|Built-in Display & Lock|~d与~p;k5|24/7 ~G ~I|24/7 护屏守护;k6|Lock ~G|立即~p;ks|Sleep ~G|一键~o;kl2|Sleep When Locked|~p~n~o;ga|~I|常驻守护;k7|Build & Task Throttling|~r编译限速;k8|Max parallel jobs|并发线程上限;ar|Auto|跟随档位;k9|Fans|~u;ka|Controlled by|控制方;kb|Details|详情;kc|CPU & Memory|CPU 与内存;kd|Load & Power|负载与电源;" +
  "m0|Auto|~n;m1|Full|全速;m2|Gentle|温和;m3|Eco|省电;m4|Strict|强限;ms0|Auto: Full open / {ac} closed~A~c|开盖全速 / ~v{ac}~A~e;ms1|Manual {prof}~A~c|手动{prof}~A~e;" +
  "a0|~l|~n刷新;a1|Language|语言;a2|Check Interval|~t;a4|Refresh|刷新;a5|Dismiss|关闭;a6|Fewer jobs|减少线程;a7|More jobs|增加线程;" +
  "r0|Retry|重试;r1|Loading…|正在加载…;r2|Unknown|未知;r3|~a|~b;r4|Closed|已~v;r5|Open|已开盖;r6|Battery|电池;r7|AC Power|电源供电;r8|~j|~w中;rb|~j~A0% Backlight|~w~A背光 0%;r9|Locked|已~p;ra|Unlocked|未~p;" +
  "t0|Nominal|正常;t1|Warm|偏热;t2|Throttling|过热降频;t3|Critical|严重过热;" +
  "g0|Disabled|未启用;g1|~6Protecting|~7~A保护中;g2|~6Thermal Cap|~7~A高温限亮;g3|Active|~7;g4|Idle|待命;ge|Enable ~I|启用~s;gd|Disable ~I|停用~s;" +
  "s0|Saving…|正在保存…;s1|Saved|已保存;s2|Reconnected|已重新连接;s3|Restores {n}% on wake|~B;s4|~H {n}%|~q {n}%;s5|Lock~E|~F~p;s6|Locked|已~p;s7|~G off|已~o;s8|Sleep~E|~F~o;" +
  "e0|~0refresh|刷新~x;e1|~0change ~i|~q调节~x;e2|~0lock|~p~x;e3|~0save|保存~x;e4|No ~f.|~y无~d。;e5|~H: 0–100.|~q需在 0–100 之间。;e6|Invalid request.|参数有误。;e7|Unknown action.|未知操作。;e8|~0sleep screen|~o~x;" +
  "b0|Disconnected|连接断开;b1|retry in {dur}|{dur}后重试;b2|~l off|~n刷新已关;b3|~mrefresh|~r刷新中;b4|Paused|暂停;b5|Updated {t}|更新于 {t};b6|Auto~A{dur}|~n~A{dur};b7|Manual|手动;b8|0% Dim|背光 0%;" +
  "p0|No limits|不限制;p1|Lower~C|降低优先级;p2|Efficiency cores only|仅能效核;p3|~m~D|~r优先级;p4|Priority +{n}|优先级 +{n};" +
  "d0|Wake target|唤醒目标;d1|No ~f|无~d;d2|Lid closed~A~a|已~v~A~b;d3|Lid closed~A~j|已~v~A~w中;d4|~1|~B;d5|Dimmed for heat|高温降亮;dm|Inactive while screen is off~Awakes at {n}%|熄屏未发光（唤醒恢复 {n}%）;" +
  "d6|Up {dur}|运行 {dur};d7|{n} cores|{n} 核;db|Mem {n}%|内存 {n}%;dc|{n} GB compressed|压缩 {n} GB;dd|Load|负载;de|CPU {n}%|CPU 限速 {n}%;df|Stay-awake on|防休眠已开;dg|System sleep|跟随休眠;dh|Low Power:|低电量：;di|On|开;dj|Off|关;dk|Off|不限;" +
  "x0|Some sensors unavailable.|部分传感器不可用。;x2|Hide|收起;" +
  "c0|Theme|外观;c1|Follow Agy|跟随 Agy;c2|Follow system|跟随系统;c3|When lid closes|~v切入;c4|Thermal ~H Cap|过热~n限亮;c5|Light|浅色;c6|Dark|深色;c7|Foreground~k|前台~t;c8|Background~k|~r~t;c9|Settings:|配置：;ca|Copy|复制;cb|Copied|已复制;cc|Invalid settings.json — kept previous config.|settings.json 有误，已保留旧配置。;" +
  "q0|Don't ask again|不再提醒;q1|Cancel|取消;q2|Confirm|确认;qt|Turn Off ~G|一键~o;" +
  "ql|Lock Mac now? ~mtasks keep running, and Touch ID or password unlocks.|立即~p？~r任务继续运行，需密码或 Touch ID 解锁。;" +
  "qs|Turn off display power? ~g stays unlocked & awake for ~mtasks — move pointer or press key to wake.|关闭显示器电源（不~p不休眠，~r任务继续运行，动鼠标或按键即~w）？;" +
  "qb|Set ~f backlight to 0%? ~g stays unlocked, and you can raise ~i anytime.|将~d背光调至 0%？不会~p，可随时调回~q。;" +
  "qg|Toggle closed-lid guard (sleeps ~f when closed undocked, restores ~i on open)?|切换~v~s（未接外屏~v~o，开盖恢复~q）？;" +
  "u0|Disconnected from ~h.|与 ~h 断开连接。;u1|~h timed out. ~8|~h 超时，~9;u2|Init failed — reopen panel.|初始化~x，请重开面板。;u3|Read-only view.|当前视图只读。;u4|Failed. ~8|操作~x，~9;" +
  "w0|~I disabled|~s已停用;w1|Keeping screen off~Awakes at {n}%|保持~o~A~2;w2|Heat cap~A~1|过热限亮~A降温恢复 {n}%;w3|Sleeps ~f closed undocked|未接外屏~v~n~o;w4|~I idle|守护空闲;" +
  "f0|macOS (auto)|macOS ~n;f3|guard disabled.|守护已停用。;f4|guard active.|守护运行中。;f5|~5|被动散热;f6|~5|无~u（被动散热）;f7|~3|~4;f8|External|外部控制;f9|Can't read fan speed|无法读取转速;fa|Fan unavailable~A{tail}|无法读~u~A{tail};fb|~3~AManaged by macOS|~4~AmacOS ~n控制;fc|Detected:|检测到：;fd|~z reads fan speed only.|~z 仅读取~u转速，不改策略。;fe|~3: {ctrl}|~4：{ctrl}";

const RT: Record<string, string> = {
  "~0": "Couldn't ", "~1": "restores {n}% on wake", "~2": "唤醒恢复 {n}%", "~3": "Read-only", "~4": "只读",
  "~5": "Passive cooling", "~6": "Active · ", "~7": "常驻已启用", "~8": "Try again.", "~9": "请重试。",
  "~a": "Screen Off", "~b": "已熄屏", "~c": "Max {n} jobs", "~d": "内建屏幕", "~e": "上限 {n} 线程",
  "~f": "built-in display", "~g": "Your Mac", "~h": "Antigravity", "~i": "brightness", "~j": "Screen On",
  "~k": " interval", "~l": "Auto refresh", "~m": "Background ", "~n": "自动", "~o": "熄屏",
  "~p": "锁屏", "~q": "亮度", "~r": "后台", "~s": "常驻守护", "~t": "检测间隔",
  "~u": "风扇", "~v": "合盖", "~w": "亮屏", "~x": "失败", "~y": "当前 Mac ", "~z": "Clam Guard",
  "~A": " · ", "~B": "唤醒后恢复 {n}%", "~C": " priority", "~D": "priority",
  "~E": " requested", "~F": "已请求", "~G": "Screen", "~H": "Brightness", "~I": "Guard",
};
export const I18N: { en: Record<string, string>; zh: Record<string, string> } = { en: {}, zh: {} };
const exp = (s: string): string => s.replace(/~[0-9a-zA-Z]/g, (m) => RT[m]);
for (const row of RAW.split(";")) {
  const [k, e, z] = row.split("|");
  I18N.en[k] = exp(e);
  I18N.zh[k] = exp(z);
}

export const MK: Record<string, string> = { auto: "m0", normal: "m1", utility: "m2", eco: "m3", strict: "m4" };

export function t(l: string, k: string, v?: Record<string, string | number>): string {
  let s = (l === "zh-CN" ? I18N.zh : I18N.en)[k] ?? I18N.en[k] ?? k;
  if (v) for (const x in v) s = s.replace(`{${x}}`, "" + v[x]);
  return s;
}

export function fmtDur(sec: unknown, l = "en", cmp?: boolean | number): string {
  if (typeof sec !== "number" || !FIN(sec) || sec < 0) return "-";
  const F = M.floor, n = F(sec), d = F(n / 86400), h = F((n % 86400) / 3600), m = F((n % 3600) / 60), s = n % 60, z = l === "zh-CN", p = cmp ? "" : " ", j = z ? p : " ";
  const u = (v: number, e: string, c: string): string => `${v}${z ? p + c : e}`;
  return d ? u(d, "d", "天") + (h ? j + u(h, "h", "小时") : "") : h ? u(h, "h", "小时") + (m ? j + u(m, "m", "分") : "") : m ? u(m, "m", "分钟") : u(s, "s", "秒");
}

export const mapBridgeError = (r: unknown, l = "en"): string => {
  const m = ("" + ((r && typeof r === "object" && "message" in r ? (r as { message?: unknown }).message : r) ?? "")).trim();
  return t(l, /^(Closed|Not connected)$/i.test(m) ? "u0" : /^Timeout:/i.test(m) ? "u1" : /^(Bad|Unsupported|Parent|Init:)/i.test(m) ? "u2" : /^No (serverTools|tool)/i.test(m) ? "u3" : "u4");
};

export const normalizeLang = (r: unknown): PanelLang | null => {
  const s = ("" + (r ?? "")).trim().toLowerCase();
  return !s || s === "auto" ? null : /^zh($|[-_])/.test(s) ? "zh-CN" : "en";
};

export interface ResolvePanelLangOptions { saved?: unknown; settingsLang?: unknown; hostLocale?: unknown; navLang?: unknown; bootLocale?: unknown; }
export function resolvePanelLang({ saved, settingsLang, hostLocale, navLang, bootLocale }: ResolvePanelLangOptions = {}): PanelLang {
  for (const x of [saved, settingsLang, hostLocale, bootLocale, navLang]) { const n = normalizeLang(x); if (n) return n; }
  return "en";
}

export function computeOptimisticState<T extends PanelSnapshot>(b: T, p: Partial<SettingsState>): T;
export function computeOptimisticState(b: null | undefined, p: Partial<SettingsState>): null | undefined;
export function computeOptimisticState(b: PanelSnapshot | null | undefined, p: Partial<SettingsState>): PanelSnapshot | null | undefined {
  if (!b) return b;
  const s: SettingsState = { ...b.settings, ...p }, tot = M.max(1, +(b.cpuTopology?.total ?? 0) || 8), bp = b.policy || {};
  let ap = bp.autoProfile || "normal";
  if (p?.acClosedProfile && !/^(warn|serious|critical)$/.test(b.thermalState ?? "") && b.lidState === "closed" && b.powerSource !== "battery") ap = s.acClosedProfile === "eco" ? "eco" : "utility";
  const ov = s.modeOverride || "auto", man = ov !== "auto", prof = man ? ov : ap, pj = b.profileJobs;
  const tj = pj ? (!man && prof === "eco" && pj.autoEco != null ? pj.autoEco : pj[prof]) : null, jo = (s.maxJobsOverride ?? 0) > 0;
  const maxJobs = jo ? M.min(s.maxJobsOverride ?? tot, tot) : tj ?? (prof === "strict" ? 1 : prof === "normal" ? tot : bp.maxJobs || tot);
  const gs = s.guardEnabled === false ? "paused" : b.guardStatus && b.guardStatus !== "paused" ? b.guardStatus : b.lidState === "closed" ? "protecting" : b.displayGuard?.thermalCapped ? "thermal_cap" : "armed";
  return {
    ...b, settings: s, guardStatus: gs,
    policy: { ...bp, profile: prof, autoProfile: ap, modeSource: man ? "manual" : "auto", maxJobs, niceLevel: ({ strict: 19, eco: 15, utility: 10, normal: 0 } as Record<string, number | undefined>)[prof] ?? bp.niceLevel ?? 0, jobsOverridden: jo },
    envVars: prof === "normal" && !jo ? {} : Object.keys(b.envVars || {}).length ? b.envVars : { MAKEFLAGS: `-j${maxJobs}` },
  };
}

const TH_SPEC: Record<string, readonly [string, BadgeKind]> = { critical: ["t3", "er"], serious: ["t2", "er"], fair: ["t1", "wn"], unknown: ["r2", "t3"] };
export function formatThermalDisplay(d: PanelSnapshot | null | undefined, l = "en"): readonly [string, BadgeKind] {
  const r: readonly [string, BadgeKind] = (d?.thermalPressure && TH_SPEC[d.thermalPressure]) || (d?.thermalState === "warn" ? TH_SPEC.serious : d?.thermalState === "unknown" ? TH_SPEC.unknown : ["t0", "ok"]);
  const base = t(l, r[0]), rawT = d?.temperatureC ?? d?.temperature_c;
  return [rawT != null && FIN(+rawT) ? `${base} · ${(+rawT).toFixed(1)}°C` : base, r[1]];
}

export function describeSessionDisplay(d: PanelSnapshot | null | undefined, l = "en"): { displayText: string; lockText: string; combined: string; asleep: boolean | null; zeroBacklight: boolean; locked: boolean | null } {
  const ds = d?.display, ca = ds?.confirmedAsleep, da = ds?.asleep, rs = ca === true || da === true ? true : d?.displayAsleep ?? d?.display_asleep ?? (ds?.available ? ca ?? da : null) ?? null;
  const rl = d?.screenLocked ?? d?.screen_locked ?? null, asleep = typeof rs === "boolean" ? rs : null, locked = typeof rl === "boolean" ? rl : null;
  const zeroBacklight = asleep === false && d?.lidState !== "closed" && ds?.percent === 0;
  const displayText = asleep === null ? "" : t(l, asleep ? "r3" : "r8"), lockText = locked === null ? "" : t(l, locked ? "r9" : "ra");
  return { displayText, lockText, combined: [displayText, lockText].filter(Boolean).join(" · "), asleep, zeroBacklight, locked };
}

export function describeThrottleSummary(d: PanelSnapshot | null | undefined, l = "en"): string {
  const s = d?.settings || {}, p = d?.policy || {}, tot = M.max(1, +(d?.cpuTopology?.total ?? 0) || 8), jobs = M.max(1, +(p.maxJobs ?? tot) || tot), ov = s.modeOverride || "auto";
  return ov === "auto" ? t(l, "ms0", { ac: t(l, MK[s.acClosedProfile || "utility"] || "m2"), n: jobs }) : t(l, "ms1", { prof: t(l, MK[p.profile || ov] || "m1"), n: jobs });
}

export const describeGuardStatus = (d: PanelSnapshot | null | undefined, rp: number, l = "en"): string => {
  const st = d?.settings?.guardEnabled === false ? "paused" : d?.guardStatus || (d?.displayGuard ? "armed" : "idle");
  return t(l, ({ paused: "w0", protecting: "w1", thermal_cap: "w2", armed: "w3" } as Record<string, string>)[st] || "w4", { n: st === "thermal_cap" && d?.displayGuard?.preThermalBrightness != null ? M.round(d.displayGuard.preThermalBrightness * 100) : rp });
};

const rpm = (n: unknown): string => M.max(0, M.round(+(n ?? 0) || 0)).toLocaleString("en-US");
export function describeFanState(f: FanState | null | undefined, l = "en", gp?: boolean): FanDescription {
  const z = l === "zh-CN", sep = z ? "、" : ", ", st = f?.status || "unavailable", fs = f?.fans || [], ex = f?.externalManagers || [], mon = f?.detectedMonitors || [];
  const y = f?.ownershipMode === "yield", sm = f?.smcMode || (st === "unavailable" ? "unknown" : st === "fanless" ? "none" : "auto"), rc = f?.controller || (sm === "unknown" ? UNK : SYS);
  const tr = (k: string, v?: Record<string, string | number>): string => t(l, k, v);
  const base = rc === SYS ? tr("f0") : rc === MAN ? tr("b7") : rc.startsWith(`${MAN} (`) && rc.endsWith(")") ? `${tr("b7")} · ${rc.slice(MAN.length + 2, -1).split(/,\s*/).join(sep)}` : rc === UNK ? tr("r2") : rc;
  const ctrl = ex.length && (rc === SYS || rc === UNK) ? `${base} · ${ex.join(sep)}` : base, gT = tr(gp ? "f3" : "f4"), fd = tr("fd"), ro = tr("f7");
  if (st === "fanless") return { status: st, rpmText: tr("f6"), showController: false, controller: ctrl, badgeText: ro, badgeKind: "in", tooltip: fd, caption: `${tr("f5")}${z ? "；" : " — "}${gT}` };
  const rpmText = st === "ok" && fs.length === 2 ? (z ? `左 ${rpm(fs[0].rpm)} · 右 ${rpm(fs[1].rpm)} RPM` : `L ${rpm(fs[0].rpm)} · R ${rpm(fs[1].rpm)} RPM`) : st === "ok" && fs.length ? `${fs.map((x) => rpm(x.rpm)).join(" · ")} RPM` : tr("f9");
  const smL = tr(sm === "manual" ? "b7" : sm === "auto" ? "f0" : "r2");
  const caption = st === "unavailable" ? tr("fa", { tail: gT }) : ex.length ? `${ro} · ${smL} · ${ex.join(sep)}` : sm === "manual" || sm === "unknown" ? `${ro} · ${smL}` : mon.length ? `${ro} · ${tr("fc")} ${mon.join(sep)}` : tr("fb");
  return { status: st, rpmText, showController: true, controller: ctrl, badgeText: y ? tr("f8") : ro, badgeKind: y ? "wn" : "in", tooltip: y ? tr("fe", { ctrl }) : fd, caption };
}
