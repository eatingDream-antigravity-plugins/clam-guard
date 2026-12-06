use crate::guard::{read_display_info, set_brightness_synced, BrightnessAction, DisplayInfo};
use crate::i18n::{detect_lang, parse_lang_tag, Lang};
use crate::launchagent::is_launchagent_active;
use crate::platform::display_ffi::{DisplayBackend, LockScreenOutcome};
use crate::platform::fan::{FanSensorSource, FanTelemetry};
use crate::platform::macos::{round1, MemorySummary, ProbeBackend};
use crate::policy::{
    build_env_vars, compute_policy, compute_profile_jobs, format_lid, format_power,
    format_profile_name, format_thermal, CpuTopology, Policy, ProfileJobs,
};
use crate::state::{
    abbreviate_home, file_fingerprint, format_iso8601_utc, guard_state_path, load_guard_state,
    load_guard_state_opt, now_epoch_ms, settings_path, sha256_hex_16, try_read_settings,
    write_settings, DaemonLock, DisplayGuardSummary, FileFingerprint, Settings, SettingsPatch,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const TELEMETRY_CACHE_TTL_MS: u64 = 1500;

fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostTelemetry {
    pub hostname: String,
    pub chip: String,
    pub macos_version: String,
    pub uptime_seconds: u64,
    pub load_avg: [f64; 3],
    pub memory: MemorySummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryPaths {
    pub settings_path: String,
    pub binary_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetrySnapshot {
    pub timestamp: String,
    pub locale: String,
    pub host: HostTelemetry,
    pub lid_state: String,
    pub clamshell_causes_sleep: String,
    pub power_source: String,
    pub battery_pct: Option<u32>,
    pub battery_detail: String,
    pub thermal_state: String,
    pub thermal_pressure: String,
    #[serde(default, alias = "temperature_c")]
    pub temperature_c: Option<f64>,
    #[serde(default, alias = "screen_locked")]
    pub screen_locked: Option<bool>,
    #[serde(default, alias = "display_asleep")]
    pub display_asleep: Option<bool>,
    pub cpu_speed_limit_pct: Option<u32>,
    pub low_power_mode: String,
    pub cpu_topology: CpuTopology,
    pub settings: Settings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_error: Option<String>,
    pub policy: Policy,
    pub profile_jobs: ProfileJobs,
    pub env_vars: BTreeMap<String, String>,
    pub display: DisplayInfo,
    pub fan: FanTelemetry,
    pub display_guard: Option<DisplayGuardSummary>,
    pub guard_status: String,
    pub degraded: bool,
    pub paths: TelemetryPaths,
    pub hash: String,
}

#[derive(Debug, Clone)]
pub struct CollectedTelemetry {
    pub snapshot: Arc<TelemetrySnapshot>,
    pub server_ms: u64,
    pub from_cache: bool,
    pub stale: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnchangedPayload {
    pub unchanged: bool,
    pub hash: String,
    pub timestamp: String,
    pub server_ms: u64,
    pub from_cache: bool,
    pub stale: bool,
}

pub fn compute_telemetry_hash(s: &TelemetrySnapshot) -> String {
    let canonical = json!({
        "locale": s.locale,
        "host": {
            "hostname": s.host.hostname,
            "chip": s.host.chip,
            "macosVersion": s.host.macos_version,
            "uptimeMinutes": s.host.uptime_seconds / 60,
            "loadAvg": s.host.load_avg,
            "memory": s.host.memory,
        },
        "lidState": s.lid_state,
        "clamshellCausesSleep": s.clamshell_causes_sleep,
        "powerSource": s.power_source,
        "batteryPct": s.battery_pct,
        "batteryDetail": s.battery_detail,
        "thermalState": s.thermal_state,
        "thermalPressure": s.thermal_pressure,
        "temperatureC": s.temperature_c,
        "screenLocked": s.screen_locked,
        "displayAsleep": s.display_asleep,
        "cpuSpeedLimitPct": s.cpu_speed_limit_pct,
        "lowPowerMode": s.low_power_mode,
        "cpuTopology": s.cpu_topology,
        "settings": s.settings,
        "settingsError": s.settings_error,
        "policy": s.policy,
        "profileJobs": s.profile_jobs,
        "envVars": s.env_vars,
        "display": s.display,
        "fan": {
            "status": s.fan.status,
            "fans": s.fan.fans,
            "smcMode": s.fan.smc_mode,
            "controller": s.fan.controller,
            "externalManagers": s.fan.external_managers,
            "detectedMonitors": s.fan.detected_monitors,
            "ownershipMode": s.fan.ownership_mode,
            "readOnly": s.fan.read_only,
            "stale": s.fan.stale,
            "note": s.fan.note,
        },
        "displayGuard": s.display_guard,
        "guardStatus": s.guard_status,
        "degraded": s.degraded,
    });
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    sha256_hex_16(&bytes)
}

pub fn format_fan(fan: &FanTelemetry, lang: Lang) -> String {
    let readings = match (lang, fan.status.as_str()) {
        (Lang::ZhCn, "fanless") => "无风扇".to_string(),
        (Lang::En, "fanless") => "fanless".to_string(),
        (Lang::ZhCn, "unavailable") => "风扇传感器不可用".to_string(),
        (Lang::En, "unavailable") => "fan sensors unavailable".to_string(),
        _ => fan
            .fans
            .iter()
            .map(|f| {
                let label = match (lang, f.label.as_str()) {
                    (Lang::ZhCn, "Left") => "左侧".to_string(),
                    (Lang::ZhCn, "Right") => "右侧".to_string(),
                    (Lang::ZhCn, _) => format!("风扇 {}", u16::from(f.id) + 1),
                    (Lang::En, label) => label.to_string(),
                };
                format!("{label} {} RPM", f.rpm)
            })
            .collect::<Vec<_>>()
            .join(", "),
    };
    let mode_desc = match (lang, fan.smc_mode.as_str()) {
        (Lang::ZhCn, "manual") => "SMC 手动",
        (Lang::ZhCn, "auto") => "SMC 自动",
        (Lang::ZhCn, "none") => "被动散热",
        (Lang::ZhCn, _) => "SMC 模式未知",
        (Lang::En, "manual") => "SMC manual",
        (Lang::En, "auto") => "SMC auto",
        (Lang::En, "none") => "passive",
        (Lang::En, _) => "SMC mode unknown",
    };
    let software = if !fan.external_managers.is_empty() {
        let joined = fan.external_managers.join(", ");
        match lang {
            Lang::ZhCn => format!("，检测到风扇控制软件：{joined}"),
            Lang::En => format!(", detected fan control: {joined}"),
        }
    } else if !fan.detected_monitors.is_empty() {
        let joined = fan.detected_monitors.join(", ");
        match lang {
            Lang::ZhCn => format!("，检测到监测软件：{joined}"),
            Lang::En => format!(", detected monitor: {joined}"),
        }
    } else {
        String::new()
    };
    match lang {
        Lang::ZhCn => format!("{readings}（只读，{mode_desc}{software}）"),
        Lang::En => format!("{readings} (read-only, {mode_desc}{software})"),
    }
}

pub fn format_screen_locked(screen_locked: Option<bool>, lang: Lang) -> &'static str {
    match (lang, screen_locked) {
        (Lang::ZhCn, Some(true)) => "已锁屏",
        (Lang::ZhCn, Some(false)) => "未锁屏",
        (Lang::ZhCn, None) => "未知",
        (Lang::En, Some(true)) => "Locked",
        (Lang::En, Some(false)) => "Unlocked",
        (Lang::En, None) => "Unknown",
    }
}

pub fn format_display_asleep(display_asleep: Option<bool>, lang: Lang) -> &'static str {
    match (lang, display_asleep) {
        (Lang::ZhCn, Some(true)) => "已熄屏",
        (Lang::ZhCn, Some(false)) => "亮屏中",
        (Lang::ZhCn, None) => "未知",
        (Lang::En, Some(true)) => "Screen Off",
        (Lang::En, Some(false)) => "Screen On",
        (Lang::En, None) => "Unknown",
    }
}

pub fn summarize_for_model(s: &TelemetrySnapshot) -> String {
    let lang = parse_lang_tag(&s.locale).unwrap_or(Lang::En);
    let lid_label = format_lid(&s.lid_state, lang);
    let power_label = format_power(&s.power_source, s.battery_pct, lang);
    let therm_label = format_thermal(
        &s.thermal_state,
        &s.thermal_pressure,
        s.temperature_c,
        s.cpu_speed_limit_pct,
        lang,
    );
    let prof_label = format_profile_name(&s.policy.profile, lang);
    let lock_label = format_screen_locked(s.screen_locked, lang);
    let sleep_label = format_display_asleep(s.display_asleep, lang);

    match lang {
        Lang::ZhCn => {
            let disp_desc = if s.display.available {
                if s.display.lid_closed || s.display.mode == "saved_target" {
                    let ext = if s.display.external_count > 0 {
                        format!("，外接 {} 台", s.display.external_count)
                    } else {
                        String::new()
                    };
                    let panel_state = if s.display.internal_offline
                        || s.display.confirmed_asleep
                        || s.display_asleep == Some(true)
                    {
                        "已熄屏"
                    } else {
                        "亮屏中"
                    };
                    format!(
                        "已合盖（{panel_state}{ext}），唤醒后恢复 {}%",
                        s.display.saved_percent.unwrap_or(20)
                    )
                } else if s.display.confirmed_asleep || s.display_asleep == Some(true) {
                    format!(
                        "已熄屏，唤醒后恢复 {}%",
                        s.display.saved_percent.or(s.display.percent).unwrap_or(20)
                    )
                } else if s.display.percent == Some(0) {
                    "0%（亮屏 · 背光 0%）".to_string()
                } else {
                    format!("{}%（亮屏中）", s.display.percent.unwrap_or(0))
                }
            } else {
                format!("无内建显示器（{sleep_label}）")
            };
            let guard_desc = match s.guard_status.as_str() {
                "protecting" => "保护中",
                "thermal_cap" => "高温降亮",
                "armed" => "运行中",
                "paused" => "已暂停",
                _ => "空闲",
            };
            [
                format!("Clam Guard（{} · {}）", s.host.hostname, s.host.chip),
                format!(
                    "- 机盖：{lid_label}（{sleep_label} · {lock_label}），电源：{power_label}，温度：{therm_label}"
                ),
                format!(
                    "- 性能模式：{prof_label}，并发上限 {} 个任务",
                    s.policy.max_jobs
                ),
                format!(
                    "- 系统负载：{:.2} / {:.2} / {:.2}，内存：{:.1}/{:.1} GB ({}%)",
                    s.host.load_avg[0],
                    s.host.load_avg[1],
                    s.host.load_avg[2],
                    s.host.memory.used_gb,
                    s.host.memory.total_gb,
                    s.host.memory.used_pct
                ),
                format!("- 风扇：{}", format_fan(&s.fan, lang)),
                format!("- 内建屏幕：{disp_desc}（合盖守护：{guard_desc}）"),
            ]
            .join("\n")
        }
        Lang::En => {
            let disp_desc = if s.display.available {
                if s.display.lid_closed || s.display.mode == "saved_target" {
                    let ext = if s.display.external_count > 0 {
                        format!(", {} external", s.display.external_count)
                    } else {
                        String::new()
                    };
                    let panel_state = if s.display.internal_offline
                        || s.display.confirmed_asleep
                        || s.display_asleep == Some(true)
                    {
                        "Screen Off"
                    } else {
                        "Screen On"
                    };
                    format!(
                        "closed ({panel_state}{ext}), restores {}% on wake",
                        s.display.saved_percent.unwrap_or(20)
                    )
                } else if s.display.confirmed_asleep || s.display_asleep == Some(true) {
                    format!(
                        "Screen Off, restores {}% on wake",
                        s.display.saved_percent.or(s.display.percent).unwrap_or(20)
                    )
                } else if s.display.percent == Some(0) {
                    "0% (Screen On · 0% Backlight)".to_string()
                } else {
                    format!("{}% (Screen On)", s.display.percent.unwrap_or(0))
                }
            } else {
                format!("no built-in display ({sleep_label})")
            };
            let guard_desc = match s.guard_status.as_str() {
                "protecting" => "protecting",
                "thermal_cap" => "dimmed for heat",
                "armed" => "active",
                "paused" => "paused",
                _ => "idle",
            };
            [
                format!("Clam Guard ({} · {})", s.host.hostname, s.host.chip),
                format!(
                    "- Lid: {lid_label} ({sleep_label} · {lock_label}), Power: {power_label}, Thermal: {therm_label}"
                ),
                format!(
                    "- Performance Mode: {prof_label}, max {} parallel jobs",
                    s.policy.max_jobs
                ),
                format!(
                    "- Load Avg: {:.2} / {:.2} / {:.2}, Memory: {:.1}/{:.1} GB ({}%)",
                    s.host.load_avg[0],
                    s.host.load_avg[1],
                    s.host.load_avg[2],
                    s.host.memory.used_gb,
                    s.host.memory.total_gb,
                    s.host.memory.used_pct
                ),
                format!("- Fans: {}", format_fan(&s.fan, lang)),
                format!("- Built-in Display: {disp_desc} (guard: {guard_desc})"),
            ]
            .join("\n")
        }
    }
}

struct CachedEntry {
    at: Instant,
    gen: u64,
    settings_fp: FileFingerprint,
    guard_fp: FileFingerprint,
    snapshot: Arc<TelemetrySnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeMode {
    Cached,
    LiveFast,
    FullFresh,
}

struct InFlightSlot {
    gen: u64,
    mode: ProbeMode,
    result: Option<Arc<TelemetrySnapshot>>,
    aborted: bool,
}

struct LeaderCleanup<'a, P: ProbeBackend, D: DisplayBackend> {
    engine: &'a TelemetryEngine<P, D>,
    slot: Arc<(Mutex<InFlightSlot>, Condvar)>,
    completed: bool,
}

impl<P: ProbeBackend, D: DisplayBackend> Drop for LeaderCleanup<'_, P, D> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        {
            let mut guard = lock_unpoisoned(&self.engine.state);
            if guard
                .in_flight
                .as_ref()
                .map(|s| Arc::ptr_eq(s, &self.slot))
                .unwrap_or(false)
            {
                guard.in_flight = None;
            }
        }
        let (lock, cvar) = &*self.slot;
        lock_unpoisoned(lock).aborted = true;
        cvar.notify_all();
    }
}

struct Coalescer {
    cache: Option<CachedEntry>,
    in_flight: Option<Arc<(Mutex<InFlightSlot>, Condvar)>>,
}

struct SettingsWatchState {
    last_fp: FileFingerprint,
    last_good: Settings,
    last_error: Option<String>,
}

pub struct TelemetryEngine<P: ProbeBackend, D: DisplayBackend> {
    data_dir: PathBuf,
    binary_path: String,
    probe: P,
    display: D,
    fan: Box<dyn FanSensorSource>,
    cache_ttl_ms: u64,
    settings_gen: AtomicU64,
    bg_guard_active: AtomicBool,
    swr_refreshing: AtomicBool,
    guard_wake: (Mutex<u64>, Condvar),
    settings_watch: Mutex<SettingsWatchState>,
    state: Mutex<Coalescer>,
}

impl<P: ProbeBackend, D: DisplayBackend> TelemetryEngine<P, D> {
    pub fn new(
        data_dir: PathBuf,
        binary_path: String,
        probe: P,
        display: D,
        fan: impl FanSensorSource + 'static,
    ) -> Self {
        Self::with_ttl(
            data_dir,
            binary_path,
            probe,
            display,
            fan,
            TELEMETRY_CACHE_TTL_MS,
        )
    }

    fn with_ttl(
        data_dir: PathBuf,
        binary_path: String,
        probe: P,
        display: D,
        fan: impl FanSensorSource + 'static,
        cache_ttl_ms: u64,
    ) -> Self {
        let init_fp = file_fingerprint(&settings_path(&data_dir));
        let (last_good, last_error) = match try_read_settings(&data_dir) {
            Ok(s) => (s, None),
            Err(e) => (Settings::default(), Some(e)),
        };
        Self {
            data_dir,
            binary_path,
            probe,
            display,
            fan: Box::new(fan),
            cache_ttl_ms,
            settings_gen: AtomicU64::new(0),
            bg_guard_active: AtomicBool::new(false),
            swr_refreshing: AtomicBool::new(false),
            guard_wake: (Mutex::new(0), Condvar::new()),
            settings_watch: Mutex::new(SettingsWatchState {
                last_fp: init_fp,
                last_good,
                last_error,
            }),
            state: Mutex::new(Coalescer {
                cache: None,
                in_flight: None,
            }),
        }
    }

    /// Non-destructive hot-reload of `settings.json` on `(mtime_ns, size, ino)` change.
    /// Fails closed on syntax/validation errors: preserves `last_good` and surfaces `settingsError`.
    pub fn reload_settings_if_changed(&self) -> (Settings, Option<String>) {
        let fp = file_fingerprint(&settings_path(&self.data_dir));
        let mut sw = lock_unpoisoned(&self.settings_watch);
        if fp != sw.last_fp {
            sw.last_fp = fp;
            match try_read_settings(&self.data_dir) {
                Ok(s) => {
                    sw.last_good = s;
                    sw.last_error = None;
                }
                Err(e) => {
                    sw.last_error = Some(e);
                }
            }
            self.settings_gen.fetch_add(1, Ordering::SeqCst);
        }
        (sw.last_good.clone(), sw.last_error.clone())
    }

    pub fn set_bg_guard_active(&self, active: bool) {
        self.bg_guard_active.store(active, Ordering::SeqCst);
        self.invalidate_cache();
    }

    pub fn notify_guard_wake(&self) {
        let (lock, cvar) = &self.guard_wake;
        let mut seq = lock_unpoisoned(lock);
        *seq = seq.wrapping_add(1);
        cvar.notify_all();
    }

    pub fn wait_guard_interval(&self, dur: Duration, stop: &AtomicBool) {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let (lock, cvar) = &self.guard_wake;
        let guard = lock_unpoisoned(lock);
        let cur = *guard;
        let _ = cvar.wait_timeout_while(guard, dur, |seq| {
            *seq == cur && !stop.load(Ordering::SeqCst)
        });
    }

    pub fn invalidate_cache(&self) {
        self.settings_gen.fetch_add(1, Ordering::SeqCst);
        let mut guard = lock_unpoisoned(&self.state);
        guard.cache = None;
    }

    #[cfg(test)]
    fn expire_cache_for_test(&self) {
        let mut guard = lock_unpoisoned(&self.state);
        if let Some(ref mut c) = guard.cache {
            if let Some(past) = Instant::now().checked_sub(Duration::from_secs(60)) {
                c.at = past;
            }
        }
    }

    pub fn prewarm(self: &Arc<Self>) {
        let _ = self.collect(true);
    }

    /// Persist settings and asynchronously wake any fallback guard loop.
    /// Does NOT run blocking hardware guard ticks or synchronous telemetry probes inside the mutation.
    pub fn configure(&self, patch: &SettingsPatch) -> Result<Settings, String> {
        let updated = write_settings(&self.data_dir, patch)
            .map_err(|e| format!("failed to write settings: {e}"))?;
        {
            let mut sw = lock_unpoisoned(&self.settings_watch);
            sw.last_fp = file_fingerprint(&settings_path(&self.data_dir));
            sw.last_good = updated.clone();
            sw.last_error = None;
        }
        if patch.guard_enabled.is_some()
            || patch.thermal_bright_cap_pct.is_some()
            || patch.lock_auto_sleep.is_some()
        {
            self.notify_guard_wake();
        }
        self.invalidate_cache();
        Ok(updated)
    }

    /// Apply user brightness safely under `FileLock` and invalidate cached telemetry.
    /// Callers sequence `collect(true)` separately so mutations never re-enter the coalescer.
    pub fn set_brightness(
        &self,
        percent: f64,
        lid_override: Option<bool>,
    ) -> Result<BrightnessAction, String> {
        let action = set_brightness_synced(
            &self.data_dir,
            percent,
            lid_override,
            &self.probe,
            &self.display,
        )?;
        self.invalidate_cache();
        Ok(action)
    }

    pub fn detect_lang(&self) -> Lang {
        let (settings, _) = self.reload_settings_if_changed();
        detect_lang(settings.lang.as_deref())
    }

    pub fn sleep_display(&self) -> Result<(bool, u64), String> {
        let t0 = Instant::now();
        if !self.display.sleep_display_now() {
            return Err(
                "failed to put display to sleep via IOKit or pmset displaysleepnow".to_string(),
            );
        }
        self.invalidate_cache();
        let all_asleep = || {
            let (builtins, externals) = self.display.get_displays();
            if builtins.is_empty() && externals.is_empty() {
                self.probe.probe_hardware_live_fast().display_asleep == Some(true)
            } else {
                builtins
                    .iter()
                    .chain(externals.iter())
                    .all(|&id| self.display.is_asleep(id) == Some(true))
            }
        };
        #[cfg_attr(not(all(target_os = "macos", not(test))), allow(unused_mut))]
        let mut asleep_now = all_asleep();
        #[cfg(all(target_os = "macos", not(test)))]
        if !asleep_now {
            for _ in 0..3 {
                std::thread::sleep(Duration::from_millis(40));
                if all_asleep() {
                    asleep_now = true;
                    break;
                }
            }
            self.invalidate_cache();
        }
        let server_ms = t0.elapsed().as_millis() as u64;
        Ok((asleep_now, server_ms))
    }

    pub fn lock_screen(&self) -> Result<(LockScreenOutcome, u64, u64), String> {
        let t0 = Instant::now();
        let outcome = self.display.lock_screen_now()?;
        self.invalidate_cache();
        let locked_at_ms = now_epoch_ms() as u64;
        let server_ms = t0.elapsed().as_millis() as u64;
        Ok((outcome, locked_at_ms, server_ms))
    }

    fn disk_fingerprints(&self) -> (FileFingerprint, FileFingerprint) {
        (
            file_fingerprint(&settings_path(&self.data_dir)),
            file_fingerprint(&guard_state_path(&self.data_dir)),
        )
    }

    fn run_leader(
        &self,
        req_gen: u64,
        mode: ProbeMode,
        slot: Arc<(Mutex<InFlightSlot>, Condvar)>,
    ) -> Arc<TelemetrySnapshot> {
        let mut cleanup = LeaderCleanup {
            engine: self,
            slot: Arc::clone(&slot),
            completed: false,
        };
        let (settings_fp, guard_fp) = self.disk_fingerprints();
        let snapshot = Arc::new(self.probe_snapshot(mode));
        {
            let mut guard = lock_unpoisoned(&self.state);
            // Generation-fenced cache update: never overwrite cache if settings/brightness changed!
            if self.settings_gen.load(Ordering::SeqCst) == req_gen {
                guard.cache = Some(CachedEntry {
                    at: Instant::now(),
                    gen: req_gen,
                    settings_fp,
                    guard_fp,
                    snapshot: Arc::clone(&snapshot),
                });
            }
            if guard
                .in_flight
                .as_ref()
                .map(|s| Arc::ptr_eq(s, &slot))
                .unwrap_or(false)
            {
                guard.in_flight = None;
            }
        }
        let (lock, cvar) = &*slot;
        lock_unpoisoned(lock).result = Some(Arc::clone(&snapshot));
        cleanup.completed = true;
        cvar.notify_all();
        snapshot
    }

    /// Collect live or cached telemetry with strict single-flight coalescing, generation fencing,
    /// and passive disk fingerprint observation for external guard daemons.
    pub fn collect(&self, force: bool) -> CollectedTelemetry {
        self.collect_with_mode(if force {
            ProbeMode::FullFresh
        } else {
            ProbeMode::Cached
        })
    }

    /// Immediate `< 5ms` panel-open refresh that updates in-memory SWR so both `resources/read`
    /// (`collect_swr` `< 0.2ms`) and `ontoolresult` paint `< 1s`-old live telemetry on Frame 1.
    pub fn collect_panel_open(&self, explicit_fresh: Option<bool>) -> CollectedTelemetry {
        match explicit_fresh {
            Some(true) => self.collect_with_mode(ProbeMode::FullFresh),
            Some(false) => self.collect_with_mode(ProbeMode::Cached),
            None => self.collect_with_mode(ProbeMode::LiveFast),
        }
    }

    fn collect_with_mode(&self, mode: ProbeMode) -> CollectedTelemetry {
        let t0 = Instant::now();
        let _ = self.reload_settings_if_changed();
        let req_gen = self.settings_gen.load(Ordering::SeqCst);
        let cur_fps = if mode == ProbeMode::Cached {
            Some(self.disk_fingerprints())
        } else {
            None
        };

        let follower_slot: Option<Arc<(Mutex<InFlightSlot>, Condvar)>>;
        let leader_slot: Option<Arc<(Mutex<InFlightSlot>, Condvar)>>;

        {
            let mut guard = lock_unpoisoned(&self.state);
            if let Some((settings_fp, guard_fp)) = cur_fps {
                if let Some(ref c) = guard.cache {
                    if c.gen == req_gen
                        && c.settings_fp == settings_fp
                        && c.guard_fp == guard_fp
                        && (c.at.elapsed().as_millis() as u64) < self.cache_ttl_ms
                    {
                        return CollectedTelemetry {
                            snapshot: Arc::clone(&c.snapshot),
                            server_ms: 0,
                            from_cache: true,
                            stale: false,
                        };
                    }
                }
            }

            if let Some(ref existing) = guard.in_flight {
                let slot_gen = lock_unpoisoned(&existing.0).gen;
                if slot_gen == req_gen {
                    follower_slot = Some(Arc::clone(existing));
                    leader_slot = None;
                } else {
                    let slot = Arc::new((
                        Mutex::new(InFlightSlot {
                            gen: req_gen,
                            mode,
                            result: None,
                            aborted: false,
                        }),
                        Condvar::new(),
                    ));
                    guard.in_flight = Some(Arc::clone(&slot));
                    follower_slot = None;
                    leader_slot = Some(slot);
                }
            } else {
                let slot = Arc::new((
                    Mutex::new(InFlightSlot {
                        gen: req_gen,
                        mode,
                        result: None,
                        aborted: false,
                    }),
                    Condvar::new(),
                ));
                guard.in_flight = Some(Arc::clone(&slot));
                follower_slot = None;
                leader_slot = Some(slot);
            }
        }

        if let Some(slot) = follower_slot {
            let (lock, cvar) = &*slot;
            let mut st = lock_unpoisoned(lock);
            while st.result.is_none() && !st.aborted {
                st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            let leader_sufficient = matches!(
                (mode, st.mode),
                (ProbeMode::Cached, _)
                    | (
                        ProbeMode::LiveFast,
                        ProbeMode::LiveFast | ProbeMode::FullFresh
                    )
                    | (ProbeMode::FullFresh, ProbeMode::FullFresh)
            );
            if !leader_sufficient {
                drop(st);
                return self.collect_with_mode(mode);
            }
            if let Some(ref snap) = st.result {
                return CollectedTelemetry {
                    snapshot: Arc::clone(snap),
                    server_ms: t0.elapsed().as_millis() as u64,
                    from_cache: false,
                    stale: false,
                };
            }
            drop(st);
            return CollectedTelemetry {
                snapshot: Arc::new(self.probe_snapshot(mode)),
                server_ms: t0.elapsed().as_millis() as u64,
                from_cache: false,
                stale: false,
            };
        }

        let snapshot = if let Some(slot) = leader_slot {
            self.run_leader(req_gen, mode, slot)
        } else {
            Arc::new(self.probe_snapshot(mode))
        };

        CollectedTelemetry {
            snapshot,
            server_ms: t0.elapsed().as_millis() as u64,
            from_cache: false,
            stale: false,
        }
    }

    /// Non-blocking stale-while-revalidate telemetry read for `<2ms` SSR boot.
    /// Returns cached telemetry immediately if present (spawning a background refresh if stale
    /// or fingerprints drifted), and probes synchronously only when completely cold.
    pub fn collect_swr(self: &Arc<Self>) -> CollectedTelemetry
    where
        P: 'static,
        D: 'static,
    {
        let _ = self.reload_settings_if_changed();
        let req_gen = self.settings_gen.load(Ordering::SeqCst);
        let (settings_fp, guard_fp) = self.disk_fingerprints();

        let cached_entry = {
            let guard = lock_unpoisoned(&self.state);
            if let Some(ref c) = guard.cache {
                let fresh = c.gen == req_gen
                    && c.settings_fp == settings_fp
                    && c.guard_fp == guard_fp
                    && (c.at.elapsed().as_millis() as u64) < self.cache_ttl_ms;
                Some((Arc::clone(&c.snapshot), fresh, guard.in_flight.is_none()))
            } else {
                None
            }
        };

        match cached_entry {
            Some((snapshot, true, _)) => CollectedTelemetry {
                snapshot,
                server_ms: 0,
                from_cache: true,
                stale: false,
            },
            Some((snapshot, false, no_in_flight)) => {
                if no_in_flight
                    && self
                        .swr_refreshing
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                {
                    let engine = Arc::clone(self);
                    if std::thread::Builder::new()
                        .name("clamshell-swr".into())
                        .spawn(move || {
                            struct Reset<'a>(&'a AtomicBool);
                            impl Drop for Reset<'_> {
                                fn drop(&mut self) {
                                    self.0.store(false, Ordering::SeqCst);
                                }
                            }
                            let _reset = Reset(&engine.swr_refreshing);
                            let _ = engine.collect(false);
                        })
                        .is_err()
                    {
                        self.swr_refreshing.store(false, Ordering::SeqCst);
                    }
                }
                CollectedTelemetry {
                    snapshot,
                    server_ms: 0,
                    from_cache: true,
                    stale: true,
                }
            }
            None => self.collect(false),
        }
    }

    pub fn refresh_json(
        &self,
        if_hash: Option<&str>,
        force: bool,
    ) -> (bool, Value, Arc<TelemetrySnapshot>) {
        let collected = self.collect(force);
        let clean_hash = if_hash.map(str::trim).unwrap_or("");
        if !clean_hash.is_empty() && clean_hash == collected.snapshot.hash {
            let payload = serde_json::to_value(UnchangedPayload {
                unchanged: true,
                hash: collected.snapshot.hash.clone(),
                timestamp: collected.snapshot.timestamp.clone(),
                server_ms: collected.server_ms,
                from_cache: collected.from_cache,
                stale: collected.stale,
            })
            .unwrap_or_else(|_| json!({ "unchanged": true }));
            return (true, payload, collected.snapshot);
        }

        let mut val = serde_json::to_value(&*collected.snapshot).unwrap_or_else(|_| json!({}));
        if let Some(obj) = val.as_object_mut() {
            obj.insert("unchanged".into(), json!(false));
            obj.insert("serverMs".into(), json!(collected.server_ms));
            obj.insert("fromCache".into(), json!(collected.from_cache));
            obj.insert("stale".into(), json!(collected.stale));
        }
        (false, val, collected.snapshot)
    }

    fn probe_snapshot(&self, mode: ProbeMode) -> TelemetrySnapshot {
        let (settings, settings_error) = self.reload_settings_if_changed();
        let lang = detect_lang(settings.lang.as_deref());
        let guard_opt = load_guard_state_opt(&self.data_dir);
        let guard_for_disp = guard_opt
            .clone()
            .unwrap_or_else(|| load_guard_state(&self.data_dir));
        let host_info = self.probe.static_host();
        let hw = match mode {
            ProbeMode::FullFresh => self.probe.probe_hardware_fresh(),
            ProbeMode::LiveFast => self.probe.probe_hardware_live_fast(),
            ProbeMode::Cached => self.probe.probe_hardware(),
        };
        let fresh_fan = mode != ProbeMode::Cached;
        let display = read_display_info(&self.display, &hw.lid_state, &guard_for_disp);
        let display_asleep = if hw.display_asleep == Some(true) {
            Some(true)
        } else if display.available && !display.internal_offline {
            Some(display.confirmed_asleep)
        } else {
            hw.display_asleep
        };
        let temperature_c = hw.temperature_c.filter(|v| v.is_finite()).map(round1);
        let display_guard = guard_opt.as_ref().map(DisplayGuardSummary::from);

        let runner_active = self.bg_guard_active.load(Ordering::SeqCst)
            || is_launchagent_active()
            || DaemonLock::is_active(&self.data_dir);
        let effective_thermal_cap = guard_for_disp.machine.thermal_capped
            && !guard_for_disp.user_intent.user_override_thermal;
        let guard_status = if !settings.guard_enabled {
            "paused"
        } else if runner_active && hw.lid_state == "closed" {
            "protecting"
        } else if runner_active && effective_thermal_cap {
            "thermal_cap"
        } else if runner_active {
            "armed"
        } else {
            "idle"
        }
        .to_string();

        let policy = compute_policy(
            &hw.lid_state,
            &hw.power_source,
            hw.battery_pct,
            &hw.thermal_state,
            &host_info.cpu_topology,
            &settings,
        );
        let profile_jobs = compute_profile_jobs(&host_info.cpu_topology, hw.battery_pct);
        let env_vars = build_env_vars(&policy);

        let mut snap = TelemetrySnapshot {
            timestamp: format_iso8601_utc(now_epoch_ms()),
            locale: lang.code().to_string(),
            host: HostTelemetry {
                hostname: host_info.hostname,
                chip: host_info.chip,
                macos_version: host_info.macos_version,
                uptime_seconds: hw.uptime_seconds,
                load_avg: hw.load_avg,
                memory: hw.memory,
            },
            lid_state: hw.lid_state,
            clamshell_causes_sleep: hw.clamshell_causes_sleep,
            power_source: hw.power_source,
            battery_pct: hw.battery_pct,
            battery_detail: hw.battery_detail,
            thermal_state: hw.thermal_state,
            thermal_pressure: hw.thermal_pressure,
            temperature_c,
            screen_locked: hw.screen_locked,
            display_asleep,
            cpu_speed_limit_pct: hw.cpu_speed_limit_pct,
            low_power_mode: hw.low_power_mode,
            cpu_topology: host_info.cpu_topology,
            settings,
            settings_error,
            policy,
            profile_jobs,
            env_vars,
            display,
            fan: self.fan.sample(fresh_fan),
            display_guard,
            guard_status,
            degraded: hw.degraded,
            paths: TelemetryPaths {
                settings_path: abbreviate_home(&settings_path(&self.data_dir)),
                binary_path: abbreviate_home(Path::new(&self.binary_path)),
            },
            hash: String::new(),
        };
        snap.hash = compute_telemetry_hash(&snap);
        snap
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::fan::TestFanSensor;
    use crate::platform::macos::{HardwareProbe, StaticHostInfo};
    use std::sync::atomic::AtomicUsize;

    struct FakeProbe {
        delay_ms: u64,
        calls: Arc<AtomicUsize>,
        uptime: Arc<AtomicU64>,
        lid_closed: Arc<AtomicBool>,
    }

    impl ProbeBackend for FakeProbe {
        fn static_host(&self) -> StaticHostInfo {
            StaticHostInfo {
                hostname: "test-mac".into(),
                chip: "Apple M1 Pro".into(),
                macos_version: "15.4".into(),
                cpu_topology: CpuTopology {
                    total: 8,
                    performance_cores: 6,
                    efficiency_cores: 2,
                },
            }
        }
        fn lid_closed_fast(&self) -> Option<bool> {
            Some(self.lid_closed.load(Ordering::Relaxed))
        }
        fn probe_hardware(&self) -> HardwareProbe {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(self.delay_ms));
            }
            let closed = self.lid_closed.load(Ordering::Relaxed);
            HardwareProbe {
                lid_state: if closed { "closed" } else { "open" }.into(),
                clamshell_causes_sleep: "no".into(),
                power_source: "battery".into(),
                battery_pct: Some(85),
                battery_detail: "-InternalBattery-0\t85%; discharging".into(),
                thermal_state: "ok".into(),
                thermal_pressure: "nominal".into(),
                temperature_c: Some(41.8),
                screen_locked: Some(false),
                display_asleep: Some(closed),
                cpu_speed_limit_pct: None,
                low_power_mode: "0".into(),
                memory: MemorySummary {
                    total_gb: 16.0,
                    used_gb: 8.5,
                    compressed_gb: 1.2,
                    used_pct: 53,
                },
                load_avg: [1.5, 1.25, 1.1],
                uptime_seconds: self.uptime.load(Ordering::Relaxed),
                degraded: false,
            }
        }
    }

    struct FakeDisplay {
        brightness: Arc<Mutex<f32>>,
    }

    impl DisplayBackend for FakeDisplay {
        fn get_displays(&self) -> (Vec<u32>, Vec<u32>) {
            (vec![1], vec![])
        }
        fn is_asleep(&self, _id: u32) -> Option<bool> {
            Some(false)
        }
        fn get_brightness(&self, _id: u32) -> Option<f32> {
            Some(*self.brightness.lock().unwrap())
        }
        fn set_brightness(&self, _id: u32, level: f32) -> bool {
            *self.brightness.lock().unwrap() = level;
            true
        }
        fn sleep_display_now(&self) -> bool {
            true
        }
        fn lock_screen_now(&self) -> Result<LockScreenOutcome, String> {
            Ok(LockScreenOutcome {
                method: "mock",
                verified: true,
            })
        }
    }

    #[test]
    fn fan_readings_change_hash_but_resampling_identical_values_does_not() {
        struct MutableFan(Arc<Mutex<FanTelemetry>>);
        impl FanSensorSource for MutableFan {
            fn sample(&self, fresh: bool) -> FanTelemetry {
                let mut fan = self.0.lock().unwrap();
                if fresh {
                    fan.sampled_at_ms += 1;
                }
                fan.clone()
            }
        }
        let fan = Arc::new(Mutex::new(TestFanSensor("active:2140,2210").sample(false)));
        let dir = std::env::temp_dir().join(format!("clamshell-fan-hash-{}", std::process::id()));
        let engine = TelemetryEngine::new(
            dir,
            "mac-clamshell-mcp".into(),
            FakeProbe {
                delay_ms: 0,
                calls: Arc::new(AtomicUsize::new(0)),
                uptime: Arc::new(AtomicU64::new(3600)),
                lid_closed: Arc::new(AtomicBool::new(false)),
            },
            FakeDisplay {
                brightness: Arc::new(Mutex::new(0.7)),
            },
            MutableFan(Arc::clone(&fan)),
        );
        let initial = engine.collect(false);
        assert_eq!(initial.snapshot.fan.fans[0].rpm, 2140);
        let fresh = engine.collect(true);
        assert!(fresh.snapshot.fan.sampled_at_ms > initial.snapshot.fan.sampled_at_ms);
        assert_eq!(fresh.snapshot.hash, initial.snapshot.hash);

        fan.lock().unwrap().fans[0].rpm = 2400;
        assert!(engine.collect(false).from_cache);
        let (unchanged, payload, snapshot) = engine.refresh_json(Some(&fresh.snapshot.hash), true);
        assert!(!unchanged);
        assert_ne!(fresh.snapshot.hash, snapshot.hash);
        assert_eq!(payload["fan"]["fans"][0]["rpm"], 2400);
    }

    #[test]
    fn etag_dedup_single_flight_generation_fencing_and_bg_guard() {
        let dir =
            std::env::temp_dir().join(format!("mac-clamshell-tel-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let calls = Arc::new(AtomicUsize::new(0));
        let uptime = Arc::new(AtomicU64::new(3600));
        let lid_closed = Arc::new(AtomicBool::new(false));
        let bright = Arc::new(Mutex::new(0.70f32));

        let engine = Arc::new(TelemetryEngine::with_ttl(
            dir.clone(),
            "mac-clamshell-mcp".into(),
            FakeProbe {
                delay_ms: 40,
                calls: Arc::clone(&calls),
                uptime: Arc::clone(&uptime),
                lid_closed: Arc::clone(&lid_closed),
            },
            FakeDisplay {
                brightness: Arc::clone(&bright),
            },
            TestFanSensor("active:2140,2210"),
            2500,
        ));
        engine.set_bg_guard_active(true);

        // 1. 8 concurrent force=true calls coalesce into EXACTLY 1 probe!
        let mut handles = Vec::new();
        for _ in 0..8 {
            let e = Arc::clone(&engine);
            handles.push(std::thread::spawn(move || e.collect(true)));
        }
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(results[0].snapshot.guard_status, "armed");
        let h0 = results[0].snapshot.hash.clone();
        assert_eq!(h0.len(), 16);

        // 2. Sub-minute uptime tick + forced refresh still returns unchanged: true
        uptime.store(3615, Ordering::Relaxed);
        let (unchanged, payload, _) = engine.refresh_json(Some(&h0), true);
        assert!(unchanged);
        assert_eq!(payload["unchanged"], true);
        assert!(payload.get("host").is_none());

        // 3. Brightness update changes hash and returns live brightness (sequenced separately from collect)
        let act = engine.set_brightness(45.0, Some(false)).unwrap();
        let upd = engine.collect(true);
        assert!(act.applied);
        assert_eq!(upd.snapshot.display.percent, Some(45));
        assert_eq!(upd.snapshot.profile_jobs.normal, 8);
        assert_eq!(upd.snapshot.profile_jobs.utility, 2);
        assert_eq!(upd.snapshot.profile_jobs.eco, 2);
        assert_eq!(upd.snapshot.profile_jobs.strict, 1);
        assert_ne!(upd.snapshot.hash, h0);

        // 4. External/standalone guard records a closed lid without writing brightness; TelemetryEngine observes disk
        // fingerprint change passively without push-coupling from the guard daemon!
        lid_closed.store(true, Ordering::Relaxed);
        let ext_probe = FakeProbe {
            delay_ms: 0,
            calls: Arc::clone(&calls),
            uptime: Arc::clone(&uptime),
            lid_closed: Arc::clone(&lid_closed),
        };
        let ext_disp = FakeDisplay {
            brightness: Arc::clone(&bright),
        };
        let tick = crate::guard::run_guard_tick_locked(&dir, &ext_probe, &ext_disp).unwrap();
        assert!(tick.changed);
        assert_eq!(*bright.lock().unwrap(), 0.45);
        let closed_col = engine.collect(false);
        assert!(!closed_col.from_cache);
        assert_eq!(closed_col.snapshot.guard_status, "protecting");

        // 5. configure() wakes guard asynchronously without running blocking hardware guard ticks
        *bright.lock().unwrap() = 0.65;
        let e1 = Arc::clone(&engine);
        let t_old = std::thread::spawn(move || e1.collect(true));
        std::thread::sleep(Duration::from_millis(10));
        engine
            .configure(&SettingsPatch {
                mode_override: Some("strict".into()),
                guard_enabled: Some(true),
                ..SettingsPatch::default()
            })
            .unwrap();
        // configure() leaves the current display brightness unchanged
        assert_eq!(*bright.lock().unwrap(), 0.65);

        engine
            .configure(&SettingsPatch {
                guard_enabled: Some(false),
                ..SettingsPatch::default()
            })
            .unwrap();
        let cfg_res = engine.collect(true);
        let old_res = t_old.join().unwrap();
        assert_eq!(old_res.snapshot.policy.profile, "eco");
        assert_eq!(cfg_res.snapshot.policy.profile, "strict");
        assert_eq!(cfg_res.snapshot.guard_status, "paused");

        let cached = engine.collect(false);
        assert!(cached.from_cache);
        assert_eq!(cached.snapshot.policy.profile, "strict");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_swr_returns_cached_snapshot_without_blocking_and_refreshes_in_bg() {
        let dir =
            std::env::temp_dir().join(format!("mac-clamshell-swr-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let calls = Arc::new(AtomicUsize::new(0));
        let uptime = Arc::new(AtomicU64::new(3600));
        let lid_closed = Arc::new(AtomicBool::new(false));
        let bright = Arc::new(Mutex::new(0.70f32));

        let engine = Arc::new(TelemetryEngine::with_ttl(
            dir.clone(),
            "mac-clamshell-mcp".into(),
            FakeProbe {
                delay_ms: 80,
                calls: Arc::clone(&calls),
                uptime: Arc::clone(&uptime),
                lid_closed: Arc::clone(&lid_closed),
            },
            FakeDisplay {
                brightness: Arc::clone(&bright),
            },
            TestFanSensor("active:2140,2210"),
            5_000,
        ));

        let cold = engine.collect_swr();
        assert!(!cold.from_cache);
        assert!(!cold.stale);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(cold.snapshot.host.uptime_seconds, 3600);

        // Mark cache stale deterministically and mutate uptime; collect_swr() must return immediately without waiting 80ms.
        engine.expire_cache_for_test();
        uptime.store(3720, Ordering::Relaxed);
        let t0 = Instant::now();
        let stale = engine.collect_swr();
        let elapsed_ms = t0.elapsed().as_millis();
        assert!(
            elapsed_ms < 40,
            "SWR boot read must not block on 80ms probe (took {elapsed_ms}ms)"
        );
        assert!(stale.from_cache);
        assert!(stale.stale);
        assert_eq!(stale.server_ms, 0);
        assert_eq!(stale.snapshot.host.uptime_seconds, 3600);

        // Wait until background SWR refresh completes and releases swr_refreshing.
        for _ in 0..200 {
            if calls.load(Ordering::SeqCst) >= 2 && !engine.swr_refreshing.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let refreshed = engine.collect(false);
        assert!(refreshed.from_cache);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(refreshed.snapshot.host.uptime_seconds, 3720);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn confirmed_asleep_overrides_false_hw_probe_while_zero_backlight_stays_screen_on() {
        struct StaleAwakeProbe;
        impl ProbeBackend for StaleAwakeProbe {
            fn static_host(&self) -> StaticHostInfo {
                StaticHostInfo {
                    hostname: "xdr-mac".into(),
                    chip: "Apple M3 Max".into(),
                    macos_version: "15.4".into(),
                    cpu_topology: CpuTopology {
                        total: 14,
                        performance_cores: 10,
                        efficiency_cores: 4,
                    },
                }
            }
            fn lid_closed_fast(&self) -> Option<bool> {
                Some(false)
            }
            fn probe_hardware(&self) -> HardwareProbe {
                HardwareProbe {
                    lid_state: "open".into(),
                    clamshell_causes_sleep: "no".into(),
                    power_source: "ac".into(),
                    battery_pct: Some(100),
                    battery_detail: "-InternalBattery-0\t100%; charged".into(),
                    thermal_state: "ok".into(),
                    thermal_pressure: "nominal".into(),
                    temperature_c: Some(40.0),
                    screen_locked: Some(false),
                    // Simulate stale/buggy IOKit NormalModeActive=true returning Some(false).
                    display_asleep: Some(false),
                    cpu_speed_limit_pct: None,
                    low_power_mode: "0".into(),
                    memory: MemorySummary {
                        total_gb: 36.0,
                        used_gb: 12.0,
                        compressed_gb: 0.0,
                        used_pct: 33,
                    },
                    load_avg: [1.0, 1.0, 1.0],
                    uptime_seconds: 7200,
                    degraded: false,
                }
            }
        }

        struct ToggleDisplay {
            asleep: Arc<AtomicBool>,
            brightness: Arc<Mutex<f32>>,
        }
        impl DisplayBackend for ToggleDisplay {
            fn get_displays(&self) -> (Vec<u32>, Vec<u32>) {
                (vec![1], vec![])
            }
            fn is_asleep(&self, _id: u32) -> Option<bool> {
                Some(self.asleep.load(Ordering::SeqCst))
            }
            fn get_brightness(&self, _id: u32) -> Option<f32> {
                Some(*self.brightness.lock().unwrap())
            }
            fn set_brightness(&self, _id: u32, level: f32) -> bool {
                *self.brightness.lock().unwrap() = level;
                true
            }
            fn sleep_display_now(&self) -> bool {
                true
            }
            fn lock_screen_now(&self) -> Result<LockScreenOutcome, String> {
                Ok(LockScreenOutcome {
                    method: "mock",
                    verified: true,
                })
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "mac-clamshell-xdr-asleep-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut gs = load_guard_state(&dir);
        gs.user_intent.saved_brightness = 1.0;
        crate::state::save_guard_state(&dir, &gs).unwrap();

        let asleep = Arc::new(AtomicBool::new(true));
        let brightness = Arc::new(Mutex::new(1.0f32));
        let engine = TelemetryEngine::new(
            dir.clone(),
            "mac-clamshell-mcp".into(),
            StaleAwakeProbe,
            ToggleDisplay {
                asleep: Arc::clone(&asleep),
                brightness: Arc::clone(&brightness),
            },
            TestFanSensor("active:0,0"),
        );

        // 1. Display asleep (confirmed_asleep == true) overrides hw.display_asleep == Some(false) in both ZH and EN.
        engine
            .configure(&SettingsPatch {
                lang: Some("zh-CN".into()),
                ..SettingsPatch::default()
            })
            .unwrap();
        let snap_zh = engine.collect(true).snapshot;
        assert!(snap_zh.display.confirmed_asleep);
        assert_eq!(snap_zh.display_asleep, Some(true));
        let sum_zh = summarize_for_model(&snap_zh);
        assert!(
            sum_zh.contains("开盖（已熄屏 · 未锁屏）"),
            "unexpected zh lid summary: {sum_zh}"
        );
        assert!(
            sum_zh.contains("已熄屏，唤醒后恢复 100%"),
            "unexpected zh display summary: {sum_zh}"
        );

        engine
            .configure(&SettingsPatch {
                lang: Some("en".into()),
                ..SettingsPatch::default()
            })
            .unwrap();
        let snap_en = engine.collect(true).snapshot;
        assert_eq!(snap_en.display_asleep, Some(true));
        let sum_en = summarize_for_model(&snap_en);
        assert!(
            sum_en.contains("(Screen Off · Unlocked)"),
            "unexpected en lid summary: {sum_en}"
        );
        assert!(
            sum_en.contains("Screen Off, restores 100% on wake"),
            "unexpected en display summary: {sum_en}"
        );

        // 2. Awake at 0% backlight (confirmed_asleep == false, percent == Some(0)) still reports Screen On · 0% Backlight.
        asleep.store(false, Ordering::SeqCst);
        *brightness.lock().unwrap() = 0.0;
        engine
            .configure(&SettingsPatch {
                lang: Some("zh-CN".into()),
                ..SettingsPatch::default()
            })
            .unwrap();
        let snap_zero_zh = engine.collect(true).snapshot;
        assert!(!snap_zero_zh.display.confirmed_asleep);
        assert_eq!(snap_zero_zh.display_asleep, Some(false));
        assert_eq!(snap_zero_zh.display.percent, Some(0));
        let sum_zero_zh = summarize_for_model(&snap_zero_zh);
        assert!(
            sum_zero_zh.contains("0%（亮屏 · 背光 0%）"),
            "unexpected zh zero-backlight summary: {sum_zero_zh}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
