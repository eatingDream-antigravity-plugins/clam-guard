// Pure locale, i18n, duration, policy, guard, fan ownership, and error helpers.
const SYS = "System (macOS)";
const MAN = "Manual (SMC)";
const UNK = "Unknown";

export type PanelLang = "en" | "zh-CN";
export type BadgeKind = "ok" | "wn" | "er" | "in" | "ac" | "t3";

export interface SettingsState {
  modeOverride?: string;
  maxJobsOverride?: number;
  guardEnabled?: boolean;
  acClosedProfile?: string;
  thermalBrightCapPct?: number;
  pollIntervalSec?: number;
  bgPollIntervalSec?: number;
  lang?: string | null;
  dismissedConfirms?: string[];
  dismissed_confirms?: string[];
}

export interface PolicyState {
  profile?: string;
  autoProfile?: string;
  modeSource?: string;
  maxJobs?: number;
  niceLevel?: number;
  jobsOverridden?: boolean;
}

export interface DisplayState {
  available?: boolean;
  percent?: number;
  savedPercent?: number;
  asleep?: boolean;
  confirmedAsleep?: boolean;
  internalOffline?: boolean;
}

export interface FanEntry {
  id?: number;
  label?: string;
  rpm?: number;
  manual?: boolean;
}

export interface FanState {
  status?: string;
  fans?: FanEntry[];
  smcMode?: string;
  controller?: string;
  externalManagers?: string[];
  detectedMonitors?: string[];
  ownershipMode?: string;
  readOnly?: boolean;
  sampledAtMs?: number;
  stale?: boolean;
  note?: string;
}

export interface HostMemory {
  usedGb?: number;
  totalGb?: number;
  compressedGb?: number;
  usedPct?: number;
}

export interface HostInfo {
  hostname?: string;
  chip?: string;
  macosVersion?: string;
  uptimeSeconds?: number;
  loadAvg?: number[];
  memory?: HostMemory;
}

export interface CpuTopology {
  total?: number;
  performanceCores?: number;
  efficiencyCores?: number;
}

export interface PanelSnapshot {
  timestamp?: string;
  locale?: string;
  lidState?: string;
  clamshellCausesSleep?: string;
  powerSource?: string;
  batteryPct?: number | null;
  thermalState?: string;
  thermalPressure?: string;
  temperatureC?: number | null;
  temperature_c?: number | null;
  screenLocked?: boolean | null;
  screen_locked?: boolean | null;
  displayAsleep?: boolean | null;
  display_asleep?: boolean | null;
  lowPowerMode?: string | number;
  cpuSpeedLimitPct?: number | null;
  degraded?: boolean;
  stale?: boolean;
  unchanged?: boolean;
  bootTs?: number;
  hash?: string;
  serverMs?: number;
  guardStatus?: string;
  settingsError?: string | boolean | null;
  paths?: { settingsPath?: string };
  displayGuard?: {
    thermalCapped?: boolean;
    preThermalBrightness?: number | null;
  };
  brightnessAction?: {
    mode?: string;
    savedPercent?: number;
    percent?: number;
  };
  cpuTopology?: CpuTopology;
  host?: HostInfo;
  settings?: SettingsState;
  policy?: PolicyState;
  profileJobs?: Record<string, number | undefined>;
  envVars?: Record<string, string>;
  display?: DisplayState;
  fan?: FanState;
}

export interface FanDescription {
  status: string;
  rpmText: string;
  showController: boolean;
  controller: string;
  badgeText: string;
  badgeKind: "in" | "wn";
  tooltip: string;
  caption: string;
}

// Single-source EN/ZH table parsed into I18N.en & I18N.zh for 1:1 parity & no-CJK guard checks.
const RAW =
  "k0|Lid State|机盖状态;k1|Screen & Lock|屏幕与锁屏;k2|Temp & Fans|温度与风扇;k3|Power|电源与电池;k4|Built-in Display & Lock|内建屏幕与锁屏;k5|Closed-Lid Screen Guard|合盖自动熄屏守护;k6|Lock Screen|立即锁屏;k7|Build & Task Throttling|后台编译限速;k8|Max parallel jobs|并发线程上限;ar|Auto|跟随档位;k9|Fans|风扇;ka|Controlled by|控制方;kb|Details|详情;kc|CPU & Memory|CPU 与内存;kd|Load & Power|负载与电源;" +
  "m0|Auto|自动;m1|Full|全速;m2|Gentle|温和;m3|Eco|省电;m4|Strict|强限;ms0|Auto: Full open / {ac} closed · Max {n} jobs|开盖全速 / 合盖{ac} · 上限 {n} 线程;ms1|Manual {prof} · Max {n} jobs|手动{prof} · 上限 {n} 线程;" +
  "a0|Auto refresh|自动刷新;a1|Language|语言;a2|Check Interval|检测间隔;a4|Refresh|刷新;a5|Dismiss|关闭;a6|Fewer jobs|减少线程;a7|More jobs|增加线程;" +
  "r0|Retry|重试;r1|Loading…|正在加载…;r2|Unknown|未知;r3|Screen Off|已熄屏;r4|Closed|已合盖;r5|Open|已开盖;r6|Battery|电池;r7|AC Power|电源供电;r8|Screen On|亮屏中;r9|Locked|已锁屏;ra|Unlocked|未锁屏;" +
  "t0|Nominal|正常;t1|Warm|偏热;t2|Throttling|过热降频;t3|Critical|严重过热;" +
  "g0|Disabled|未启用;g1|Active · Protecting|常驻已启用 · 保护中;g2|Active · Thermal Cap|常驻已启用 · 高温限亮;g3|Active|常驻已启用;g4|Idle|未启用;ge|Enable Guard|启用常驻守护;gd|Disable Guard|停用常驻守护;" +
  "s0|Saving…|正在保存…;s1|Saved|已保存;s2|Reconnected|已重新连接;s3|Restores {n}% on wake|唤醒后恢复 {n}%;s4|Brightness {n}%|亮度 {n}%;s5|Lock requested|已请求锁屏;s6|Locked|已锁屏;" +
  "e0|Couldn't refresh|刷新失败;e1|Couldn't change brightness|亮度调节失败;e2|Couldn't lock|锁屏失败;e3|Couldn't save|保存失败;e4|No built-in display on this Mac.|当前 Mac 没有内建屏幕。;e5|Brightness must be between 0 and 100.|亮度需在 0 到 100 之间。;e6|Invalid request.|请求参数有误。;e7|Unknown action.|不支持的操作。;" +
  "b0|Disconnected|连接已断开;b1|retrying in {dur}|{dur}后重试;b2|Auto refresh off|自动刷新已关闭;b3|Background refresh|后台刷新中;b4|Paused|暂停;b5|Updated {t}|更新于 {t};b6|Auto · {dur}|自动 · {dur};b7|Manual|手动;b8|Off 0%|熄屏 0%;" +
  "p0|No limits|不限制;p1|Lower priority|降低优先级;p2|Efficiency cores only|仅用能效核;p3|Background priority|后台优先级;p4|Priority +{n}|优先级 +{n};" +
  "d0|Wake target|唤醒目标;d1|No built-in display|没有内建屏幕;d2|Lid closed · Screen Off|已合盖 · 已熄屏;d3|Lid closed · Screen On|已合盖 · 亮屏中;d4|restores {n}% on wake|唤醒后恢复 {n}%;d5|Dimmed for heat|高温降亮中;" +
  "d6|Up {dur}|已开机 {dur};d7|{n} cores|{n} 核;db|Mem {n}%|内存 {n}%;dc|{n} GB compressed|已压缩 {n} GB;dd|Load|负载;de|CPU capped at {n}%|CPU 限速 {n}%;df|Stay-awake on|防休眠已开启;dg|System sleep|跟随系统休眠;dh|Low Power Mode:|低电量模式：;di|On|开;dj|Off|关;dk|Off|不限;" +
  "x0|Some hardware sensors are unavailable on this Mac.|当前 Mac 部分硬件传感器不可用。;x2|Hide|收起;" +
  "c2|Follow system|跟随系统;c3|When lid closes|合盖自动切入;c4|Thermal Brightness Cap|过热自动限亮;c7|Foreground interval|前台检测间隔;c8|Background interval|后台检测间隔;c9|Settings file:|配置文件：;ca|Copy|复制;cb|Copied|已复制;cc|Invalid settings.json — keeping last valid settings.|settings.json 格式有误，已保留上次有效配置。;" +
  "q0|Don't ask again|不再提醒;q1|Cancel|取消;q2|Confirm|确认;" +
  "ql|Lock your Mac now? Background tasks keep running, and password or Touch ID is required to unlock.|立即锁定 Mac 桌面？后台任务会继续运行，回到电脑前需密码或 Touch ID 解锁。;" +
  "qb|Turn built-in display backlight to 0%? Your Mac stays unlocked and you can raise brightness anytime.|将内建屏幕背光调至 0% 全黑？不会锁屏，可随时在此调回亮度。;" +
  "qg|Enable or disable the closed-lid screen guard service (sleeps built-in display when closed undocked and restores brightness on open)?|在 macOS 后台启用/停用合盖自动熄屏常驻服务（未接外屏合盖熄屏，开盖恢复原亮度）？;" +
  "u0|Lost connection to Antigravity.|与 Antigravity 的连接已断开。;u1|Antigravity didn't respond. Try again.|Antigravity 未响应，请重试。;u2|Failed to initialize panel. Please reopen it.|面板初始化失败，请重新打开。;u3|Actions are unavailable in this view.|当前视图不支持面板操作。;u4|Action failed. Please try again.|操作未完成，请重试。;" +
  "w0|Guard disabled|常驻守护已停用;w1|Keeping screen off · wakes at {n}%|保持熄屏 · 唤醒恢复 {n}%;w2|Dimmed for heat · restores {n}% when cool|过热限亮 · 降温恢复 {n}%;w3|Auto-sleeps closed undocked|未接外屏合盖自动熄屏;w4|Guard idle|守护未运行;" +
  "f0|macOS (auto)|macOS 自动;f3|guard disabled.|守护已停用。;f4|guard active.|守护运行中。;f5|Passive cooling|被动散热;f6|Passive cooling|无风扇（被动散热）;f7|Read-only|只读;f8|External|外部控制;f9|Can't read fan speed|无法读取转速;fa|Fan telemetry unavailable — {tail}|无法读取风扇状态 · {tail};fb|Read-only · Managed by macOS|只读 · 由 macOS 自动控制;fc|Detected:|检测到：;fd|Clam Guard reads fan telemetry only and never modifies fan curves.|Clam Guard 仅读取风扇转速，绝不修改风扇策略。;fe|Read-only: {ctrl}|只读：{ctrl};ff|Read-only|只读";

export const I18N: { en: Record<string, string>; zh: Record<string, string> } = { en: {}, zh: {} };
for (const row of RAW.split(";")) {
  const [k, e, z] = row.split("|");
  I18N.en[k] = e;
  I18N.zh[k] = z;
}

export function t(l: string, k: string, v?: Record<string, string | number>): string {
  let s = (l === "zh-CN" ? I18N.zh : I18N.en)[k] ?? I18N.en[k] ?? k;
  if (v) for (const x in v) s = s.replace(`{${x}}`, String(v[x]));
  return s;
}

export function fmtDur(sec: unknown, l = "en", cmp?: boolean | number): string {
  if (typeof sec !== "number" || !Number.isFinite(sec) || sec < 0) return "-";
  const F = Math.floor;
  const n = F(sec);
  const d = F(n / 86400);
  const h = F((n % 86400) / 3600);
  const m = F((n % 3600) / 60);
  const s = n % 60;
  const p = cmp ? "" : " ";
  const z = l === "zh-CN";
  return d
    ? z
      ? `${d}${p}天` + (h ? `${p}${h}${p}小时` : "")
      : `${d}d` + (h ? ` ${h}h` : "")
    : h
      ? z
        ? `${h}${p}小时` + (m ? `${p}${m}${p}分` : "")
        : `${h}h` + (m ? ` ${m}m` : "")
      : m
        ? z
          ? `${m}${p}分钟`
          : `${m}m`
        : z
          ? `${s}${p}秒`
          : `${s}s`;
}

export const mapBridgeError = (r: unknown, l = "en"): string => {
  const msg = r && typeof r === "object" && "message" in r ? (r as { message?: unknown }).message : r;
  const m = ("" + (msg ?? "")).trim();
  return t(
    l,
    /^(Closed|Not connected)$/i.test(m)
      ? "u0"
      : /^Timeout:/i.test(m)
        ? "u1"
        : /^(Bad|Unsupported|Parent|Init:)/i.test(m)
          ? "u2"
          : /^No (serverTools|tool)/i.test(m)
            ? "u3"
            : "u4"
  );
};

export const normalizeLang = (r: unknown): PanelLang | null => {
  const s = ("" + (r ?? "")).trim().toLowerCase();
  return !s || s === "auto" ? null : /^zh($|[-_])/.test(s) ? "zh-CN" : "en";
};

export interface ResolvePanelLangOptions {
  saved?: unknown;
  settingsLang?: unknown;
  hostLocale?: unknown;
  navLang?: unknown;
  bootLocale?: unknown;
}

export function resolvePanelLang({
  saved,
  settingsLang,
  hostLocale,
  navLang,
  bootLocale,
}: ResolvePanelLangOptions = {}): PanelLang {
  for (const x of [saved, settingsLang, hostLocale, bootLocale, navLang]) {
    const n = normalizeLang(x);
    if (n) return n;
  }
  return "en";
}

export function computeOptimisticState<T extends PanelSnapshot>(b: T, p: Partial<SettingsState>): T;
export function computeOptimisticState(b: null | undefined, p: Partial<SettingsState>): null | undefined;
export function computeOptimisticState(
  b: PanelSnapshot | null | undefined,
  p: Partial<SettingsState>
): PanelSnapshot | null | undefined {
  if (!b) return b;
  const s: SettingsState = { ...b.settings, ...p };
  const tot = Math.max(1, +(b.cpuTopology?.total ?? 0) || 8);
  const bp = b.policy || {};
  let ap = bp.autoProfile || "normal";
  if (
    p?.acClosedProfile &&
    !["warn", "serious", "critical"].includes(b.thermalState ?? "") &&
    b.lidState === "closed" &&
    b.powerSource !== "battery"
  ) {
    ap = s.acClosedProfile === "eco" ? "eco" : "utility";
  }
  const ov = s.modeOverride || "auto";
  const man = ov !== "auto";
  const prof = man ? ov : ap;
  const pj = b.profileJobs;
  const tj = pj ? (!man && prof === "eco" && pj.autoEco != null ? pj.autoEco : pj[prof]) : null;
  const jo = (s.maxJobsOverride ?? 0) > 0;
  const maxJobs = jo
    ? Math.min(s.maxJobsOverride ?? tot, tot)
    : tj ?? (prof === "strict" ? 1 : prof === "normal" ? tot : bp.maxJobs || tot);
  let gs = b.guardStatus || "armed";
  if (s.guardEnabled === false) gs = "paused";
  else if (gs === "paused") {
    gs = b.lidState === "closed" ? "protecting" : b.displayGuard?.thermalCapped ? "thermal_cap" : "armed";
  }
  const niceMap: Record<string, number | undefined> = { strict: 19, eco: 15, utility: 10, normal: 0 };
  return {
    ...b,
    settings: s,
    guardStatus: gs,
    policy: {
      ...bp,
      profile: prof,
      autoProfile: ap,
      modeSource: man ? "manual" : "auto",
      maxJobs,
      niceLevel: niceMap[prof] ?? bp.niceLevel ?? 0,
      jobsOverridden: jo,
    },
    envVars:
      prof === "normal" && !jo
        ? {}
        : Object.keys(b.envVars || {}).length
          ? b.envVars
          : { MAKEFLAGS: `-j${maxJobs}` },
  };
}

const TH_SPEC: Record<string, readonly [string, BadgeKind]> = {
  critical: ["t3", "er"],
  serious: ["t2", "er"],
  fair: ["t1", "wn"],
  unknown: ["r2", "t3"],
};

export function formatThermalDisplay(
  d: PanelSnapshot | null | undefined,
  l: string = "en"
): readonly [string, BadgeKind] {
  const r: readonly [string, BadgeKind] =
    (d?.thermalPressure && TH_SPEC[d.thermalPressure]) ||
    (d?.thermalState === "warn" ? TH_SPEC.serious : d?.thermalState === "unknown" ? TH_SPEC.unknown : ["t0", "ok"]);
  const base = t(l, r[0]);
  const rawT = d?.temperatureC ?? d?.temperature_c;
  const label =
    rawT != null && Number.isFinite(+rawT) ? `${base} · ${(+rawT).toFixed(1)}°C` : base;
  return [label, r[1]];
}

export function describeSessionDisplay(
  d: PanelSnapshot | null | undefined,
  l: string = "en"
): { displayText: string; lockText: string; combined: string; asleep: boolean | null; locked: boolean | null } {
  const rawSleep = d?.displayAsleep ?? d?.display_asleep ?? (d?.display?.available ? d?.display?.confirmedAsleep ?? d?.display?.asleep : null) ?? null;
  const rawLock = d?.screenLocked ?? d?.screen_locked ?? null;
  const asleep = typeof rawSleep === "boolean" ? rawSleep : null;
  const locked = typeof rawLock === "boolean" ? rawLock : null;
  const displayText = asleep === null ? "" : t(l, asleep ? "r3" : "r8");
  const lockText = locked === null ? "" : t(l, locked ? "r9" : "ra");
  const parts = [displayText, lockText].filter(Boolean);
  return { displayText, lockText, combined: parts.join(" · "), asleep, locked };
}

const MODE_KEYS: Record<string, string> = { auto: "m0", normal: "m1", utility: "m2", eco: "m3", strict: "m4" };

export function describeThrottleSummary(d: PanelSnapshot | null | undefined, l: string = "en"): string {
  const s = d?.settings || {};
  const p = d?.policy || {};
  const tot = Math.max(1, +(d?.cpuTopology?.total ?? 0) || 8);
  const jobs = Math.max(1, +(p.maxJobs ?? tot) || tot);
  const ov = s.modeOverride || "auto";
  if (ov === "auto") {
    const ac = t(l, MODE_KEYS[s.acClosedProfile || "utility"] || "m2");
    return t(l, "ms0", { ac, n: jobs });
  }
  const prof = t(l, MODE_KEYS[p.profile || ov] || "m1");
  return t(l, "ms1", { prof, n: jobs });
}

export const describeGuardStatus = (d: PanelSnapshot | null | undefined, rp: number, l = "en"): string => {
  const st = d?.settings?.guardEnabled === false ? "paused" : d?.guardStatus || (d?.displayGuard ? "armed" : "idle");
  const keyMap: Record<string, string> = { paused: "w0", protecting: "w1", thermal_cap: "w2", armed: "w3" };
  return t(l, keyMap[st] || "w4", {
    n:
      st === "thermal_cap" && d?.displayGuard?.preThermalBrightness != null
        ? Math.round(d.displayGuard.preThermalBrightness * 100)
        : rp,
  });
};

const rpm = (n: unknown): string => Math.max(0, Math.round(+(n ?? 0) || 0)).toLocaleString("en-US");

export function describeFanState(f: FanState | null | undefined, l = "en", gp?: boolean): FanDescription {
  const z = l === "zh-CN";
  const sep = z ? "、" : ", ";
  const st = f?.status || "unavailable";
  const fs = f?.fans || [];
  const ex = f?.externalManagers || [];
  const mon = f?.detectedMonitors || [];
  const y = f?.ownershipMode === "yield";
  const sm = f?.smcMode || (st === "unavailable" ? "unknown" : st === "fanless" ? "none" : "auto");
  const rc = f?.controller || (sm === "unknown" ? UNK : SYS);
  const base =
    rc === SYS
      ? t(l, "f0")
      : rc === MAN
        ? t(l, "b7")
        : rc.startsWith(`${MAN} (`) && rc.endsWith(")")
          ? `${t(l, "b7")} · ${rc.slice(MAN.length + 2, -1).split(/,\s*/).join(sep)}`
          : rc === UNK
            ? t(l, "r2")
            : rc;
  const ctrl = ex.length && (rc === SYS || rc === UNK) ? `${base} · ${ex.join(sep)}` : base;
  const gT = t(l, gp ? "f3" : "f4");
  const fd = t(l, "fd");
  if (st === "fanless") {
    return {
      status: st,
      rpmText: t(l, "f6"),
      showController: false,
      controller: ctrl,
      badgeText: t(l, "ff"),
      badgeKind: "in",
      tooltip: fd,
      caption: `${t(l, "f5")}${z ? "；" : " — "}${gT}`,
    };
  }
  const rpmText =
    st === "ok" && fs.length === 2
      ? z
        ? `左 ${rpm(fs[0].rpm)} · 右 ${rpm(fs[1].rpm)} RPM`
        : `L ${rpm(fs[0].rpm)} · R ${rpm(fs[1].rpm)} RPM`
      : st === "ok" && fs.length
        ? `${fs.map((x) => rpm(x.rpm)).join(" · ")} RPM`
        : t(l, "f9");
  const ro = t(l, "f7");
  const smL = t(l, sm === "manual" ? "b7" : sm === "auto" ? "f0" : "r2");
  const caption =
    st === "unavailable"
      ? t(l, "fa", { tail: gT })
      : ex.length
        ? `${ro} · ${smL} · ${ex.join(sep)}`
        : sm === "manual" || sm === "unknown"
          ? `${ro} · ${smL}`
          : mon.length
            ? `${ro} · ${t(l, "fc")} ${mon.join(sep)}`
            : t(l, "fb");
  return {
    status: st,
    rpmText,
    showController: true,
    controller: ctrl,
    badgeText: t(l, y ? "f8" : "ff"),
    badgeKind: y ? "wn" : "in",
    tooltip: y ? t(l, "fe", { ctrl }) : fd,
    caption,
  };
}
