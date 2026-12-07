use super::ProbeCache;
use serde::{Deserialize, Serialize};
#[cfg(target_os = "macos")]
use std::ffi::CString;
use std::io::Read;
use std::process::{Command, Stdio};
#[cfg(target_os = "macos")]
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
#[cfg(target_os = "macos")]
use std::time::{SystemTime, UNIX_EPOCH};

pub const CMD_TIMEOUT_MS: u64 = 2500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuTopology {
    pub total: u32,
    pub performance_cores: u32,
    pub efficiency_cores: u32,
}

impl CpuTopology {
    pub fn is_heterogeneous(&self) -> bool {
        self.performance_cores > 0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySummary {
    pub total_gb: f64,
    pub used_gb: f64,
    pub compressed_gb: f64,
    pub used_pct: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StaticHostInfo {
    pub hostname: String,
    pub chip: String,
    pub macos_version: String,
    pub cpu_topology: CpuTopology,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HardwareProbe {
    pub lid_state: String,
    pub clamshell_causes_sleep: String,
    pub power_source: String,
    pub battery_pct: Option<u32>,
    pub battery_detail: String,
    pub thermal_state: String,
    pub thermal_pressure: String,
    pub temperature_c: Option<f64>,
    pub screen_locked: Option<bool>,
    pub display_asleep: Option<bool>,
    pub cpu_speed_limit_pct: Option<u32>,
    pub low_power_mode: String,
    pub memory: MemorySummary,
    pub load_avg: [f64; 3],
    pub uptime_seconds: u64,
    pub degraded: bool,
}

pub trait ProbeBackend: Send + Sync {
    fn static_host(&self) -> StaticHostInfo;
    fn probe_hardware(&self) -> HardwareProbe;
    fn probe_hardware_fresh(&self) -> HardwareProbe {
        self.probe_hardware()
    }
    fn probe_hardware_live_fast(&self) -> HardwareProbe {
        self.probe_hardware_fresh()
    }
    /// Uncached lid probe for display write decisions.
    fn lid_closed_fast(&self) -> Option<bool>;
    fn thermal_pressure_fast(&self) -> String {
        "unknown".to_string()
    }
    /// Uncached session lock probe (`<0.1ms` IOKit / CoreGraphics, zero subprocesses).
    fn screen_locked_fast(&self) -> Option<bool> {
        None
    }
    /// Uncached real HID user idle duration in seconds (`<0.1ms` IOKit `IOHIDSystem` / CoreGraphics).
    fn hid_idle_secs_fast(&self) -> Option<f64> {
        None
    }
    /// Uncached Unix epoch timestamp (seconds) when the current screen lock started, if locked.
    fn screen_locked_since_ts_fast(&self) -> Option<f64> {
        None
    }
    /// Uncached Unix epoch timestamp (seconds) when the built-in display last powered on, if known.
    fn builtin_display_on_ts_fast(&self, _now_epoch_secs: f64) -> Option<f64> {
        None
    }
}

pub fn parse_bool_token(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

pub fn map_darwin_thermal_level(raw: u64) -> &'static str {
    match raw {
        0 => "nominal",
        1 => "fair",
        2 => "serious",
        _ => "critical",
    }
}

/// Build accurate CPU topology: when `perflevel0 == 0` (Intel / homogeneous Mac),
/// report homogeneous cores (`performance_cores = 0`, `efficiency_cores = 0`).
pub fn build_cpu_topology(total: u32, perflevel0: u32, perflevel1: u32) -> CpuTopology {
    let total = total.max(1);
    if perflevel0 == 0 {
        CpuTopology {
            total,
            performance_cores: 0,
            efficiency_cores: 0,
        }
    } else {
        let e_cores = if perflevel1 > 0 {
            perflevel1
        } else {
            total.saturating_sub(perflevel0).max(1)
        };
        CpuTopology {
            total: total.max(perflevel0 + e_cores),
            performance_cores: perflevel0,
            efficiency_cores: e_cores,
        }
    }
}

pub fn run_cmd_timeout(cmd: &str, args: &[&str], timeout_ms: u64) -> (bool, String) {
    let (code, stdout) = run_cmd_exit_code(cmd, args, timeout_ms);
    (code == Some(0), stdout)
}

pub fn run_cmd_exit_code(cmd: &str, args: &[&str], timeout_ms: u64) -> (Option<i32>, String) {
    let Ok(mut child) = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return (None, String::new());
    };

    let Some(mut stdout_pipe) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return (None, String::new());
    };

    // Drain stdout on a scoped reader thread so large output never deadlocks wait().
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::with_capacity(4096);
        let mut limited = stdout_pipe.by_ref().take(512 * 1024);
        let _ = limited.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut poll_ms = 1u64;
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(poll_ms));
                poll_ms = (poll_ms * 2).min(8);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let stdout = reader.join().unwrap_or_default();
    (code, stdout)
}

pub fn parse_ioreg_clamshell(out: &str) -> (String, String) {
    let mut lid = "unknown".to_string();
    let mut causes_sleep = "unknown".to_string();
    for line in out.lines() {
        if lid == "unknown" && line.contains("\"AppleClamshellState\"") {
            if let Some((_, rhs)) = line.split_once('=') {
                if let Some(b) = parse_bool_token(rhs) {
                    lid = if b { "closed" } else { "open" }.to_string();
                }
            }
        }
        if causes_sleep == "unknown" && line.contains("\"AppleClamshellCausesSleep\"") {
            if let Some((_, rhs)) = line.split_once('=') {
                if let Some(b) = parse_bool_token(rhs) {
                    causes_sleep = if b { "yes" } else { "no" }.to_string();
                }
            }
        }
        if lid != "unknown" && causes_sleep != "unknown" {
            break;
        }
    }
    (lid, causes_sleep)
}

pub fn parse_pmset_batt(out: &str) -> (String, Option<u32>, String) {
    let power_source = if out.contains("Battery Power") {
        "battery"
    } else if out.contains("AC Power") {
        "ac"
    } else {
        "unknown"
    }
    .to_string();

    let mut pct = None;
    let bytes = out.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'%' && i > 0 {
            let mut start = i;
            while start > 0 && bytes[start - 1].is_ascii_digit() {
                start -= 1;
            }
            if start < i {
                if let Ok(n) = out[start..i].parse::<u32>() {
                    pct = Some(n);
                    break;
                }
            }
        }
    }

    let detail = out
        .lines()
        .nth(1)
        .map(|l| l.trim().to_string())
        .unwrap_or_default();

    (power_source, pct, detail)
}

/// Parse `pmset -g therm`. Returns `(thermal_state, cpu_speed_limit_pct)` where `cpu_speed_limit_pct`
/// is `Some(pct)` ONLY when Intel XCPM `CPU_Speed_Limit` was actually reported by macOS.
pub fn parse_pmset_therm(out: &str) -> (String, Option<u32>) {
    let mut thermal_state = "unknown";
    let mut speed_limit = None;
    let mut has_level = false;
    let mut no_warning = false;

    for line in out.lines() {
        let low = line.to_ascii_lowercase();
        if low.contains("no thermal warning") {
            no_warning = true;
        }
        if low.contains("thermal_level")
            || (low.contains("thermal warning level") && line.contains('='))
        {
            has_level = true;
        }
        if line.contains("CPU_Speed_Limit") {
            if let Some((_, rhs)) = line.split_once('=') {
                let digits: String = rhs.chars().filter(|c| c.is_ascii_digit()).collect();
                if let Ok(v) = digits.parse::<u32>() {
                    speed_limit = Some(v);
                    if v < 90 {
                        thermal_state = "warn";
                    } else if thermal_state == "unknown" {
                        thermal_state = "ok";
                    }
                }
            }
        }
        if line.contains("CPU_Scheduler_Limit") {
            if let Some((_, rhs)) = line.split_once('=') {
                let digits: String = rhs.chars().filter(|c| c.is_ascii_digit()).collect();
                if let Ok(v) = digits.parse::<u32>() {
                    if v < 90 {
                        thermal_state = "warn";
                    } else if thermal_state == "unknown" {
                        thermal_state = "ok";
                    }
                }
            }
        }
    }

    if has_level && !no_warning {
        thermal_state = "warn";
    } else if no_warning && thermal_state == "unknown" {
        thermal_state = "ok";
    }
    (thermal_state.to_string(), speed_limit)
}

pub fn resolve_thermal_status(
    mock_therm: Option<&str>,
    mock_pressure: Option<&str>,
    darwin_pressure: Option<&str>,
    pmset_out: &str,
) -> (String, String, Option<u32>) {
    if let Some(raw) = mock_pressure.or(mock_therm) {
        let trimmed = raw.trim().to_ascii_lowercase();
        if let Some(rest) = trimmed.strip_prefix("intel_warn:") {
            let spd = rest.parse::<u32>().ok().unwrap_or(72);
            return ("warn".to_string(), "serious".to_string(), Some(spd));
        }
        return match trimmed.as_str() {
            "nominal" | "ok" | "0" => ("ok".to_string(), "nominal".to_string(), None),
            "fair" | "moderate" | "1" => ("ok".to_string(), "fair".to_string(), None),
            "serious" | "heavy" | "warn" | "2" => ("warn".to_string(), "serious".to_string(), None),
            "critical" | "trapping" | "3" => ("warn".to_string(), "critical".to_string(), None),
            _ => ("unknown".to_string(), "unknown".to_string(), None),
        };
    }

    let (pm_state, speed_limit) = parse_pmset_therm(pmset_out);
    let pressure = darwin_pressure
        .unwrap_or(match pm_state.as_str() {
            "warn" => "serious",
            "ok" => "nominal",
            _ => "unknown",
        })
        .to_string();
    let state = if pm_state == "warn" || matches!(pressure.as_str(), "serious" | "critical") {
        "warn"
    } else if pressure == "unknown" {
        "unknown"
    } else {
        "ok"
    }
    .to_string();
    (state, pressure, speed_limit)
}

pub fn parse_low_power_mode(out: &str) -> String {
    for line in out.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("lowpowermode") {
            if let Some(val) = rest.split_whitespace().next() {
                if !val.is_empty() {
                    return val.to_string();
                }
            }
        }
    }
    "unknown".to_string()
}

pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[cfg(target_os = "macos")]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(target_os = "macos")]
mod native {
    use super::*;

    pub fn sysctl_string(name: &str) -> Option<String> {
        let cname = CString::new(name).ok()?;
        let mut size: libc::size_t = 0;
        let rc = unsafe {
            libc::sysctlbyname(
                cname.as_ptr(),
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || size == 0 || size > 4096 {
            return None;
        }
        let mut buf = vec![0u8; size];
        let rc = unsafe {
            libc::sysctlbyname(
                cname.as_ptr(),
                buf.as_mut_ptr() as *mut libc::c_void,
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return None;
        }
        buf.truncate(size.min(buf.len()));
        while buf.last() == Some(&0) {
            buf.pop();
        }
        String::from_utf8(buf).ok()
    }

    pub fn sysctl_u64(name: &str) -> Option<u64> {
        let cname = CString::new(name).ok()?;
        let mut raw = [0u8; 8];
        let mut size = raw.len();
        let rc = unsafe {
            libc::sysctlbyname(
                cname.as_ptr(),
                raw.as_mut_ptr() as *mut libc::c_void,
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 {
            if size == 8 {
                return Some(u64::from_ne_bytes(raw));
            }
            if size == 4 {
                return Some(u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]) as u64);
            }
        }
        // Fallback explicit 32-bit query for keys that reject 8-byte buffers.
        let mut v32: u32 = 0;
        let mut s32 = std::mem::size_of::<u32>();
        let rc32 = unsafe {
            libc::sysctlbyname(
                cname.as_ptr(),
                (&mut v32 as *mut u32) as *mut libc::c_void,
                &mut s32,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc32 == 0 && s32 == std::mem::size_of::<u32>() {
            Some(v32 as u64)
        } else {
            None
        }
    }

    pub fn hostname() -> String {
        let mut buf = [0u8; 256];
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        if rc != 0 {
            return "Mac".to_string();
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    }

    pub fn load_avg() -> [f64; 3] {
        let mut arr = [0.0f64; 3];
        let n = unsafe { libc::getloadavg(arr.as_mut_ptr(), 3) };
        if n == 3 {
            [round2(arr[0]), round2(arr[1]), round2(arr[2])]
        } else {
            [0.0, 0.0, 0.0]
        }
    }

    pub fn uptime_seconds() -> u64 {
        let Ok(cname) = CString::new("kern.boottime") else {
            return 0;
        };
        let mut tv = libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        };
        let mut size = std::mem::size_of::<libc::timeval>();
        let rc = unsafe {
            libc::sysctlbyname(
                cname.as_ptr(),
                (&mut tv as *mut libc::timeval) as *mut libc::c_void,
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || tv.tv_sec <= 0 {
            return 0;
        }
        let now_sec = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        (now_sec - tv.tv_sec).max(0) as u64
    }

    #[repr(C)]
    #[derive(Default)]
    struct VmStatistics64 {
        free_count: u32,
        active_count: u32,
        inactive_count: u32,
        wire_count: u32,
        zero_fill_count: u64,
        reactivations: u64,
        pageins: u64,
        pageouts: u64,
        faults: u64,
        cow_faults: u64,
        lookups: u64,
        hits: u64,
        purges: u64,
        purgeable_count: u32,
        speculative_count: u32,
        decompressions: u64,
        compressions: u64,
        swapins: u64,
        swapouts: u64,
        compressor_page_count: u32,
        throttled_count: u32,
        external_page_count: u32,
        internal_page_count: u32,
        total_uncompressed_pages_in_compressor: u64,
    }

    extern "C" {
        fn mach_host_self() -> u32;
        fn host_page_size(host: u32, out_page_size: *mut usize) -> i32;
        fn host_statistics64(
            host_priv: u32,
            flavor: i32,
            host_info_out: *mut i32,
            host_info_out_cnt: *mut u32,
        ) -> i32;

        fn notify_register_check(name: *const libc::c_char, out_token: *mut libc::c_int) -> u32;
        fn notify_get_state(token: libc::c_int, state64: *mut u64) -> u32;
        fn notify_cancel(token: libc::c_int) -> u32;
    }

    pub fn thermal_pressure_level() -> Option<&'static str> {
        const KEY: &[u8] = b"com.apple.system.thermalpressurelevel\0";
        static TOKEN: Mutex<Option<libc::c_int>> = Mutex::new(None);

        let mut guard = TOKEN.lock().unwrap_or_else(|e| e.into_inner());
        for _attempt in 0..2 {
            let tok = match *guard {
                Some(t) => t,
                None => {
                    let mut out_tok: libc::c_int = -1;
                    let rc = unsafe {
                        notify_register_check(KEY.as_ptr() as *const libc::c_char, &mut out_tok)
                    };
                    if rc != 0 || out_tok < 0 {
                        return None;
                    }
                    *guard = Some(out_tok);
                    out_tok
                }
            };
            let mut state64: u64 = 0;
            let rc = unsafe { notify_get_state(tok, &mut state64) };
            if rc == 0 {
                return Some(map_darwin_thermal_level(state64));
            }
            unsafe {
                let _ = notify_cancel(tok);
            }
            *guard = None;
        }
        None
    }

    fn cached_host_port() -> u32 {
        // Cache mach_host_self() once to avoid leaking Mach send rights across probes.
        static HOST_PORT: OnceLock<u32> = OnceLock::new();
        *HOST_PORT.get_or_init(|| unsafe { mach_host_self() })
    }

    pub fn memory_summary() -> MemorySummary {
        const HOST_VM_INFO64: i32 = 4;
        let total_bytes = sysctl_u64("hw.memsize").unwrap_or(16 * 1073741824);
        let mut page_size: usize = 16384;
        let mut vm = VmStatistics64::default();
        // Matches HOST_VM_INFO64_REV0_COUNT (38 integer_t words); kernel caps writes to `count`.
        let mut count = (std::mem::size_of::<VmStatistics64>() / std::mem::size_of::<i32>()) as u32;
        let host = cached_host_port();
        unsafe {
            let _ = host_page_size(host, &mut page_size);
        }
        let rc = unsafe {
            host_statistics64(
                host,
                HOST_VM_INFO64,
                (&mut vm as *mut VmStatistics64) as *mut i32,
                &mut count,
            )
        };
        if rc != 0 {
            return MemorySummary {
                total_gb: round1(total_bytes as f64 / 1073741824.0),
                used_gb: 0.0,
                compressed_gb: 0.0,
                used_pct: 0,
            };
        }
        let ps = page_size as u64;
        let active = (vm.active_count as u64) * ps;
        let wired = (vm.wire_count as u64) * ps;
        let compressed = (vm.compressor_page_count as u64) * ps;
        let used = total_bytes.min(active.saturating_add(wired).saturating_add(compressed));
        let used_pct = if total_bytes > 0 {
            ((used as f64 / total_bytes as f64) * 100.0)
                .round()
                .min(100.0) as u32
        } else {
            0
        };
        MemorySummary {
            total_gb: round1(total_bytes as f64 / 1073741824.0),
            used_gb: round1(used as f64 / 1073741824.0),
            compressed_gb: round1(compressed as f64 / 1073741824.0),
            used_pct,
        }
    }

    type IoRegistryGetRootEntryFn = unsafe extern "C" fn(main_port: u32) -> u32;
    type IoServiceMatchingFn = unsafe extern "C" fn(name: *const libc::c_char) -> *mut libc::c_void;
    type IoServiceGetMatchingServiceFn =
        unsafe extern "C" fn(main_port: u32, matching: *mut libc::c_void) -> u32;
    type IoServiceGetMatchingServicesFn = unsafe extern "C" fn(
        main_port: u32,
        matching: *mut libc::c_void,
        existing: *mut u32,
    ) -> i32;
    type IoIteratorNextFn = unsafe extern "C" fn(iterator: u32) -> u32;
    type IoRegistryEntryCreateCfPropertyFn = unsafe extern "C" fn(
        entry: u32,
        key: *const libc::c_void,
        allocator: *const libc::c_void,
        options: u32,
    ) -> *const libc::c_void;
    type IoObjectReleaseFn = unsafe extern "C" fn(object: u32) -> i32;
    type IoServiceOpenFn =
        unsafe extern "C" fn(service: u32, task: u32, conn_type: u32, conn: *mut u32) -> i32;
    type IoServiceCloseFn = unsafe extern "C" fn(conn: u32) -> i32;
    type IoConnectCallStructMethodFn = unsafe extern "C" fn(
        conn: u32,
        selector: u32,
        input: *const libc::c_void,
        input_size: usize,
        output: *mut libc::c_void,
        output_size: *mut usize,
    ) -> i32;
    type IoPsCopyPowerSourcesInfoFn = unsafe extern "C" fn() -> *const libc::c_void;
    type IoPsCopyPowerSourcesListFn =
        unsafe extern "C" fn(blob: *const libc::c_void) -> *const libc::c_void;
    type IoPsGetPowerSourceDescriptionFn = unsafe extern "C" fn(
        blob: *const libc::c_void,
        ps: *const libc::c_void,
    ) -> *const libc::c_void;
    type IoPsGetProvidingPowerSourceTypeFn =
        unsafe extern "C" fn(blob: *const libc::c_void) -> *const libc::c_void;
    type IoHidEventSystemClientCreateFn =
        unsafe extern "C" fn(allocator: *const libc::c_void) -> *const libc::c_void;
    type IoHidEventSystemClientSetMatchingFn =
        unsafe extern "C" fn(client: *const libc::c_void, matching: *const libc::c_void);
    type IoHidEventSystemClientCopyServicesFn =
        unsafe extern "C" fn(client: *const libc::c_void) -> *const libc::c_void;
    type IoHidServiceClientCopyPropertyFn = unsafe extern "C" fn(
        service: *const libc::c_void,
        key: *const libc::c_void,
    ) -> *const libc::c_void;
    type IoHidServiceClientCopyEventFn = unsafe extern "C" fn(
        service: *const libc::c_void,
        event_type: i64,
        options: i32,
        timeout: i64,
    ) -> *const libc::c_void;
    type IoHidEventGetFloatValueFn =
        unsafe extern "C" fn(event: *const libc::c_void, field: u32) -> f64;

    type CfStringCreateWithCStringFn = unsafe extern "C" fn(
        alloc: *const libc::c_void,
        c_str: *const libc::c_char,
        encoding: u32,
    ) -> *const libc::c_void;
    type CfStringGetCStringFn = unsafe extern "C" fn(
        the_string: *const libc::c_void,
        buffer: *mut libc::c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    type CfGetTypeIdFn = unsafe extern "C" fn(cf: *const libc::c_void) -> usize;
    type CfTypeIdFn = unsafe extern "C" fn() -> usize;
    type CfBooleanGetValueFn = unsafe extern "C" fn(boolean: *const libc::c_void) -> u8;
    type CfNumberCreateFn = unsafe extern "C" fn(
        alloc: *const libc::c_void,
        the_type: isize,
        value_ptr: *const libc::c_void,
    ) -> *const libc::c_void;
    type CfNumberGetValueFn = unsafe extern "C" fn(
        number: *const libc::c_void,
        the_type: isize,
        value_ptr: *mut libc::c_void,
    ) -> u8;
    type CfArrayGetCountFn = unsafe extern "C" fn(the_array: *const libc::c_void) -> isize;
    type CfArrayGetValueAtIndexFn =
        unsafe extern "C" fn(the_array: *const libc::c_void, idx: isize) -> *const libc::c_void;
    type CfDictionaryCreateFn = unsafe extern "C" fn(
        alloc: *const libc::c_void,
        keys: *const *const libc::c_void,
        values: *const *const libc::c_void,
        num_values: isize,
        key_callbacks: *const libc::c_void,
        value_callbacks: *const libc::c_void,
    ) -> *const libc::c_void;
    type CfDictionaryGetValueFn = unsafe extern "C" fn(
        the_dict: *const libc::c_void,
        key: *const libc::c_void,
    ) -> *const libc::c_void;
    type CfDataGetLengthFn = unsafe extern "C" fn(the_data: *const libc::c_void) -> isize;
    type CfDataGetBytePtrFn = unsafe extern "C" fn(the_data: *const libc::c_void) -> *const u8;
    type CfReleaseFn = unsafe extern "C" fn(cf: *const libc::c_void);

    struct HidTempApi {
        create_client: IoHidEventSystemClientCreateFn,
        set_matching: IoHidEventSystemClientSetMatchingFn,
        copy_services: IoHidEventSystemClientCopyServicesFn,
        copy_property: IoHidServiceClientCopyPropertyFn,
        copy_event: IoHidServiceClientCopyEventFn,
        get_float: IoHidEventGetFloatValueFn,
        matching_dict: *const libc::c_void,
    }

    struct SmcTempApi {
        service_open: IoServiceOpenFn,
        service_close: IoServiceCloseFn,
        call_struct: IoConnectCallStructMethodFn,
        mach_task_self_ptr: *const u32,
    }

    struct PowerSourcesApi {
        copy_info: IoPsCopyPowerSourcesInfoFn,
        copy_list: IoPsCopyPowerSourcesListFn,
        get_desc: IoPsGetPowerSourceDescriptionFn,
        get_type: IoPsGetProvidingPowerSourceTypeFn,
    }

    struct IoKitApi {
        get_root_entry: IoRegistryGetRootEntryFn,
        service_matching: IoServiceMatchingFn,
        service_name_matching: IoServiceMatchingFn,
        get_matching_service: IoServiceGetMatchingServiceFn,
        get_matching_services: IoServiceGetMatchingServicesFn,
        iterator_next: IoIteratorNextFn,
        create_cf_property: IoRegistryEntryCreateCfPropertyFn,
        object_release: IoObjectReleaseFn,
        cf_str_get_cstring: CfStringGetCStringFn,
        cf_get_type_id: CfGetTypeIdFn,
        cf_boolean_type_id: CfTypeIdFn,
        cf_boolean_get_value: CfBooleanGetValueFn,
        cf_number_type_id: CfTypeIdFn,
        cf_number_get_value: CfNumberGetValueFn,
        cf_string_type_id: CfTypeIdFn,
        cf_array_type_id: CfTypeIdFn,
        cf_array_get_count: CfArrayGetCountFn,
        cf_array_get_value: CfArrayGetValueAtIndexFn,
        cf_dict_type_id: CfTypeIdFn,
        cf_dict_get_value: CfDictionaryGetValueFn,
        cf_data_type_id: CfTypeIdFn,
        cf_data_get_length: CfDataGetLengthFn,
        cf_data_get_byte_ptr: CfDataGetBytePtrFn,
        cf_release: CfReleaseFn,
        clamshell_key: *const libc::c_void,
        causes_sleep_key: *const libc::c_void,
        console_users_key: *const libc::c_void,
        screen_locked_key: *const libc::c_void,
        screen_locked_time_key: *const libc::c_void,
        on_console_key: *const libc::c_void,
        login_done_key: *const libc::c_void,
        hid_idle_key: *const libc::c_void,
        external_key: *const libc::c_void,
        iomfb_brightness_key: *const libc::c_void,
        display_on_cont_ts_key: *const libc::c_void,
        io_pm_key: *const libc::c_void,
        dev_power_key: *const libc::c_void,
        cur_power_key: *const libc::c_void,
        product_key: *const libc::c_void,
        batt_temp_key: *const libc::c_void,
        virt_temp_key: *const libc::c_void,
        ps_cur_cap_key: *const libc::c_void,
        ps_max_cap_key: *const libc::c_void,
        ps_is_charging_key: *const libc::c_void,
        ps_api: Option<PowerSourcesApi>,
        hid_api: Option<HidTempApi>,
        smc_api: Option<SmcTempApi>,
    }

    // Immutable CFStringRef/CFDictionaryRef + loaded system framework function pointers are safe to share.
    unsafe impl Send for IoKitApi {}
    unsafe impl Sync for IoKitApi {}

    unsafe fn load_sym(handle: *mut libc::c_void, name: &str) -> Option<*mut libc::c_void> {
        let c = CString::new(name).ok()?;
        let ptr = libc::dlsym(handle, c.as_ptr());
        if ptr.is_null() {
            None
        } else {
            Some(ptr)
        }
    }

    fn iokit_api() -> Option<&'static IoKitApi> {
        const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
        const K_CF_NUMBER_SINT32_TYPE: isize = 3;
        static API: OnceLock<Option<IoKitApi>> = OnceLock::new();
        API.get_or_init(|| unsafe {
            let iokit_path =
                CString::new("/System/Library/Frameworks/IOKit.framework/IOKit").ok()?;
            let cf_path = CString::new(
                "/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation",
            )
            .ok()?;
            let iokit = libc::dlopen(iokit_path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            let cf = libc::dlopen(cf_path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if iokit.is_null() || cf.is_null() {
                return None;
            }
            let get_root_entry = std::mem::transmute::<*mut libc::c_void, IoRegistryGetRootEntryFn>(
                load_sym(iokit, "IORegistryGetRootEntry")?,
            );
            let service_matching = std::mem::transmute::<*mut libc::c_void, IoServiceMatchingFn>(
                load_sym(iokit, "IOServiceMatching")?,
            );
            let service_name_matching =
                std::mem::transmute::<*mut libc::c_void, IoServiceMatchingFn>(load_sym(
                    iokit,
                    "IOServiceNameMatching",
                )?);
            let get_matching_service = std::mem::transmute::<
                *mut libc::c_void,
                IoServiceGetMatchingServiceFn,
            >(load_sym(iokit, "IOServiceGetMatchingService")?);
            let get_matching_services = std::mem::transmute::<
                *mut libc::c_void,
                IoServiceGetMatchingServicesFn,
            >(load_sym(iokit, "IOServiceGetMatchingServices")?);
            let iterator_next = std::mem::transmute::<*mut libc::c_void, IoIteratorNextFn>(
                load_sym(iokit, "IOIteratorNext")?,
            );
            let create_cf_property = std::mem::transmute::<
                *mut libc::c_void,
                IoRegistryEntryCreateCfPropertyFn,
            >(load_sym(iokit, "IORegistryEntryCreateCFProperty")?);
            let object_release = std::mem::transmute::<*mut libc::c_void, IoObjectReleaseFn>(
                load_sym(iokit, "IOObjectRelease")?,
            );
            let cf_str_create = std::mem::transmute::<
                *mut libc::c_void,
                CfStringCreateWithCStringFn,
            >(load_sym(cf, "CFStringCreateWithCString")?);
            let cf_str_get_cstring = std::mem::transmute::<*mut libc::c_void, CfStringGetCStringFn>(
                load_sym(cf, "CFStringGetCString")?,
            );
            let cf_get_type_id = std::mem::transmute::<*mut libc::c_void, CfGetTypeIdFn>(
                load_sym(cf, "CFGetTypeID")?,
            );
            let cf_boolean_type_id = std::mem::transmute::<*mut libc::c_void, CfTypeIdFn>(
                load_sym(cf, "CFBooleanGetTypeID")?,
            );
            let cf_boolean_get_value =
                std::mem::transmute::<*mut libc::c_void, CfBooleanGetValueFn>(load_sym(
                    cf,
                    "CFBooleanGetValue",
                )?);
            let cf_number_type_id = std::mem::transmute::<*mut libc::c_void, CfTypeIdFn>(
                load_sym(cf, "CFNumberGetTypeID")?,
            );
            let cf_number_create = std::mem::transmute::<*mut libc::c_void, CfNumberCreateFn>(
                load_sym(cf, "CFNumberCreate")?,
            );
            let cf_number_get_value = std::mem::transmute::<*mut libc::c_void, CfNumberGetValueFn>(
                load_sym(cf, "CFNumberGetValue")?,
            );
            let cf_string_type_id = std::mem::transmute::<*mut libc::c_void, CfTypeIdFn>(
                load_sym(cf, "CFStringGetTypeID")?,
            );
            let cf_array_type_id = std::mem::transmute::<*mut libc::c_void, CfTypeIdFn>(load_sym(
                cf,
                "CFArrayGetTypeID",
            )?);
            let cf_array_get_count = std::mem::transmute::<*mut libc::c_void, CfArrayGetCountFn>(
                load_sym(cf, "CFArrayGetCount")?,
            );
            let cf_array_get_value =
                std::mem::transmute::<*mut libc::c_void, CfArrayGetValueAtIndexFn>(load_sym(
                    cf,
                    "CFArrayGetValueAtIndex",
                )?);
            let cf_dict_type_id = std::mem::transmute::<*mut libc::c_void, CfTypeIdFn>(load_sym(
                cf,
                "CFDictionaryGetTypeID",
            )?);
            let cf_dict_create = std::mem::transmute::<*mut libc::c_void, CfDictionaryCreateFn>(
                load_sym(cf, "CFDictionaryCreate")?,
            );
            let cf_dict_get_value =
                std::mem::transmute::<*mut libc::c_void, CfDictionaryGetValueFn>(load_sym(
                    cf,
                    "CFDictionaryGetValue",
                )?);
            let cf_data_type_id = std::mem::transmute::<*mut libc::c_void, CfTypeIdFn>(load_sym(
                cf,
                "CFDataGetTypeID",
            )?);
            let cf_data_get_length = std::mem::transmute::<*mut libc::c_void, CfDataGetLengthFn>(
                load_sym(cf, "CFDataGetLength")?,
            );
            let cf_data_get_byte_ptr =
                std::mem::transmute::<*mut libc::c_void, CfDataGetBytePtrFn>(load_sym(
                    cf,
                    "CFDataGetBytePtr",
                )?);
            let cf_release = std::mem::transmute::<*mut libc::c_void, CfReleaseFn>(load_sym(
                cf,
                "CFRelease",
            )?);

            let mk_str = |s: &str| -> Option<*const libc::c_void> {
                let c = CString::new(s).ok()?;
                let p = cf_str_create(std::ptr::null(), c.as_ptr(), K_CF_STRING_ENCODING_UTF8);
                (!p.is_null()).then_some(p)
            };

            let clamshell_key = mk_str("AppleClamshellState")?;
            let causes_sleep_key = mk_str("AppleClamshellCausesSleep")?;
            let console_users_key = mk_str("IOConsoleUsers")?;
            let screen_locked_key = mk_str("CGSSessionScreenIsLocked")?;
            let screen_locked_time_key = mk_str("CGSSessionScreenLockedTime")?;
            let on_console_key = mk_str("kCGSSessionOnConsoleKey")?;
            let login_done_key = mk_str("kCGSessionLoginDoneKey")?;
            let hid_idle_key = mk_str("HIDIdleTime")?;
            let external_key = mk_str("external")?;
            let iomfb_brightness_key = mk_str("IOMFBBrightnessLevel")?;
            let display_on_cont_ts_key = mk_str("displayOnContinuousTimestamp")?;
            let io_pm_key = mk_str("IOPowerManagement")?;
            let dev_power_key = mk_str("DevicePowerState")?;
            let cur_power_key = mk_str("CurrentPowerState")?;
            let product_key = mk_str("Product")?;
            let batt_temp_key = mk_str("Temperature")?;
            let virt_temp_key = mk_str("VirtualTemperature")?;
            let ps_cur_cap_key = mk_str("Current Capacity")?;
            let ps_max_cap_key = mk_str("Max Capacity")?;
            let ps_is_charging_key = mk_str("Is Charging")?;

            let ps_api = (|| {
                Some(PowerSourcesApi {
                    copy_info: std::mem::transmute::<*mut libc::c_void, IoPsCopyPowerSourcesInfoFn>(
                        load_sym(iokit, "IOPSCopyPowerSourcesInfo")?,
                    ),
                    copy_list: std::mem::transmute::<*mut libc::c_void, IoPsCopyPowerSourcesListFn>(
                        load_sym(iokit, "IOPSCopyPowerSourcesList")?,
                    ),
                    get_desc: std::mem::transmute::<
                        *mut libc::c_void,
                        IoPsGetPowerSourceDescriptionFn,
                    >(load_sym(
                        iokit,
                        "IOPSGetPowerSourceDescription",
                    )?),
                    get_type: std::mem::transmute::<
                        *mut libc::c_void,
                        IoPsGetProvidingPowerSourceTypeFn,
                    >(load_sym(
                        iokit,
                        "IOPSGetProvidingPowerSourceType",
                    )?),
                })
            })();

            let hid_api = (|| {
                let create_client = std::mem::transmute::<
                    *mut libc::c_void,
                    IoHidEventSystemClientCreateFn,
                >(load_sym(iokit, "IOHIDEventSystemClientCreate")?);
                let set_matching = std::mem::transmute::<
                    *mut libc::c_void,
                    IoHidEventSystemClientSetMatchingFn,
                >(load_sym(
                    iokit,
                    "IOHIDEventSystemClientSetMatching",
                )?);
                let copy_services = std::mem::transmute::<
                    *mut libc::c_void,
                    IoHidEventSystemClientCopyServicesFn,
                >(load_sym(
                    iokit,
                    "IOHIDEventSystemClientCopyServices",
                )?);
                let copy_property = std::mem::transmute::<
                    *mut libc::c_void,
                    IoHidServiceClientCopyPropertyFn,
                >(load_sym(iokit, "IOHIDServiceClientCopyProperty")?);
                let copy_event = std::mem::transmute::<
                    *mut libc::c_void,
                    IoHidServiceClientCopyEventFn,
                >(load_sym(iokit, "IOHIDServiceClientCopyEvent")?);
                let get_float = std::mem::transmute::<*mut libc::c_void, IoHidEventGetFloatValueFn>(
                    load_sym(iokit, "IOHIDEventGetFloatValue")?,
                );
                let key_cbs = load_sym(cf, "kCFTypeDictionaryKeyCallBacks")?;
                let val_cbs = load_sym(cf, "kCFTypeDictionaryValueCallBacks")?;
                let page_k = mk_str("PrimaryUsagePage")?;
                let usage_k = mk_str("PrimaryUsage")?;
                let page_val: i32 = 0xff00; // kHIDPage_AppleVendor
                let usage_val: i32 = 0x0005; // kHIDUsage_AppleVendor_TemperatureSensor
                let page_n = cf_number_create(
                    std::ptr::null(),
                    K_CF_NUMBER_SINT32_TYPE,
                    (&raw const page_val).cast(),
                );
                let usage_n = cf_number_create(
                    std::ptr::null(),
                    K_CF_NUMBER_SINT32_TYPE,
                    (&raw const usage_val).cast(),
                );
                if page_n.is_null() || usage_n.is_null() {
                    if !page_n.is_null() {
                        cf_release(page_n);
                    }
                    if !usage_n.is_null() {
                        cf_release(usage_n);
                    }
                    cf_release(page_k);
                    cf_release(usage_k);
                    return None;
                }
                let keys = [page_k, usage_k];
                let vals = [page_n, usage_n];
                let matching_dict = cf_dict_create(
                    std::ptr::null(),
                    keys.as_ptr(),
                    vals.as_ptr(),
                    2,
                    key_cbs,
                    val_cbs,
                );
                cf_release(page_n);
                cf_release(usage_n);
                cf_release(page_k);
                cf_release(usage_k);
                if matching_dict.is_null() {
                    return None;
                }
                Some(HidTempApi {
                    create_client,
                    set_matching,
                    copy_services,
                    copy_property,
                    copy_event,
                    get_float,
                    matching_dict,
                })
            })();

            let smc_api = (|| {
                let service_open = std::mem::transmute::<*mut libc::c_void, IoServiceOpenFn>(
                    load_sym(iokit, "IOServiceOpen")?,
                );
                let service_close = std::mem::transmute::<*mut libc::c_void, IoServiceCloseFn>(
                    load_sym(iokit, "IOServiceClose")?,
                );
                let call_struct = std::mem::transmute::<
                    *mut libc::c_void,
                    IoConnectCallStructMethodFn,
                >(load_sym(iokit, "IOConnectCallStructMethod")?);
                let mach_task_self_ptr = load_sym(libc::RTLD_DEFAULT, "mach_task_self_")? as *const u32;
                Some(SmcTempApi {
                    service_open,
                    service_close,
                    call_struct,
                    mach_task_self_ptr,
                })
            })();

            Some(IoKitApi {
                get_root_entry,
                service_matching,
                service_name_matching,
                get_matching_service,
                get_matching_services,
                iterator_next,
                create_cf_property,
                object_release,
                cf_str_get_cstring,
                cf_get_type_id,
                cf_boolean_type_id,
                cf_boolean_get_value,
                cf_number_type_id,
                cf_number_get_value,
                cf_string_type_id,
                cf_array_type_id,
                cf_array_get_count,
                cf_array_get_value,
                cf_dict_type_id,
                cf_dict_get_value,
                cf_data_type_id,
                cf_data_get_length,
                cf_data_get_byte_ptr,
                cf_release,
                clamshell_key,
                causes_sleep_key,
                console_users_key,
                screen_locked_key,
                screen_locked_time_key,
                on_console_key,
                login_done_key,
                hid_idle_key,
                external_key,
                iomfb_brightness_key,
                display_on_cont_ts_key,
                io_pm_key,
                dev_power_key,
                cur_power_key,
                product_key,
                batt_temp_key,
                virt_temp_key,
                ps_cur_cap_key,
                ps_max_cap_key,
                ps_is_charging_key,
                ps_api,
                hid_api,
                smc_api,
            })
        })
        .as_ref()
    }

    impl IoKitApi {
        unsafe fn cf_bool(&self, val: *const libc::c_void) -> Option<bool> {
            if val.is_null() || (self.cf_get_type_id)(val) != (self.cf_boolean_type_id)() {
                None
            } else {
                Some((self.cf_boolean_get_value)(val) != 0)
            }
        }

        unsafe fn cf_i64(&self, val: *const libc::c_void) -> Option<i64> {
            const K_CF_NUMBER_SINT64_TYPE: isize = 4;
            if val.is_null() || (self.cf_get_type_id)(val) != (self.cf_number_type_id)() {
                return None;
            }
            let mut out: i64 = 0;
            ((self.cf_number_get_value)(val, K_CF_NUMBER_SINT64_TYPE, (&raw mut out).cast()) != 0)
                .then_some(out)
        }

        unsafe fn cf_f64(&self, val: *const libc::c_void) -> Option<f64> {
            const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;
            if val.is_null() || (self.cf_get_type_id)(val) != (self.cf_number_type_id)() {
                return None;
            }
            let mut out: f64 = 0.0;
            let ok =
                (self.cf_number_get_value)(val, K_CF_NUMBER_FLOAT64_TYPE, (&raw mut out).cast())
                    != 0;
            (ok && out.is_finite()).then_some(out)
        }

        unsafe fn cf_u64_or_data(&self, val: *const libc::c_void) -> Option<u64> {
            if val.is_null() {
                return None;
            }
            let tid = (self.cf_get_type_id)(val);
            if tid == (self.cf_number_type_id)() {
                return self.cf_i64(val).and_then(|v| u64::try_from(v).ok());
            }
            if tid == (self.cf_data_type_id)()
                && (self.cf_data_get_length)(val) == std::mem::size_of::<u64>() as isize
            {
                let ptr = (self.cf_data_get_byte_ptr)(val);
                if !ptr.is_null() {
                    let mut bytes = [0u8; 8];
                    std::ptr::copy_nonoverlapping(ptr, bytes.as_mut_ptr(), 8);
                    return Some(u64::from_ne_bytes(bytes));
                }
            }
            None
        }

        unsafe fn cf_string(&self, val: *const libc::c_void) -> Option<String> {
            const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
            if val.is_null() || (self.cf_get_type_id)(val) != (self.cf_string_type_id)() {
                return None;
            }
            let mut buf = [0u8; 128];
            let ok = (self.cf_str_get_cstring)(
                val,
                buf.as_mut_ptr().cast(),
                buf.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
            );
            if ok == 0 {
                return None;
            }
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            std::str::from_utf8(&buf[..end]).ok().map(str::to_string)
        }
    }

    /// Native sub-millisecond `IOPMrootDomain` lid + sleep-cause probe (`< 0.05ms`).
    pub fn lid_probe_iokit() -> Option<(String, String, bool)> {
        const DOMAIN: &[u8] = b"IOPMrootDomain\0";
        let api = iokit_api()?;
        unsafe {
            let matching = (api.service_matching)(DOMAIN.as_ptr() as *const libc::c_char);
            if matching.is_null() {
                return None;
            }
            let service = (api.get_matching_service)(0, matching);
            if service == 0 {
                return None;
            }
            let lid_prop =
                (api.create_cf_property)(service, api.clamshell_key, std::ptr::null(), 0);
            let sleep_prop =
                (api.create_cf_property)(service, api.causes_sleep_key, std::ptr::null(), 0);
            let _ = (api.object_release)(service);

            let sensor_absent = lid_prop.is_null();
            let lid = match api.cf_bool(lid_prop) {
                Some(true) => "closed".to_string(),
                Some(false) => "open".to_string(),
                None => "unknown".to_string(),
            };
            if !lid_prop.is_null() {
                (api.cf_release)(lid_prop);
            }

            let causes_sleep = match api.cf_bool(sleep_prop) {
                Some(true) => "yes".to_string(),
                Some(false) => "no".to_string(),
                None => "unknown".to_string(),
            };
            if !sleep_prop.is_null() {
                (api.cf_release)(sleep_prop);
            }

            Some((lid, causes_sleep, sensor_absent))
        }
    }

    /// Native sub-millisecond `AppleClamshellState` read via IOKit (`IOPMrootDomain`).
    /// Returns `Some(Some(closed))` on MacBooks, `Some(None)` on desktop Macs without a lid sensor,
    /// or `None` if IOKit FFI could not be queried (caller falls back to `/usr/sbin/ioreg`).
    pub fn lid_closed_iokit() -> Option<Option<bool>> {
        let (lid, _, sensor_absent) = lid_probe_iokit()?;
        match lid.as_str() {
            "closed" => Some(Some(true)),
            "open" => Some(Some(false)),
            _ if sensor_absent => Some(None),
            _ => None,
        }
    }

    /// Native `< 0.1ms` power source & battery percentage read via IOKit `IOPSCopyPowerSourcesInfo`.
    pub fn power_probe_iokit() -> Option<(String, Option<u32>, String)> {
        let api = iokit_api()?;
        let ps_api = api.ps_api.as_ref()?;
        unsafe {
            let blob = (ps_api.copy_info)();
            if blob.is_null() {
                return None;
            }
            let src_cf = (ps_api.get_type)(blob);
            let src_str = api.cf_string(src_cf).unwrap_or_default();
            let power_source = if src_str.contains("Battery") {
                "battery".to_string()
            } else if src_str.contains("AC") {
                "ac".to_string()
            } else {
                (api.cf_release)(blob);
                return None;
            };

            let mut pct = None;
            let mut detail = String::new();
            let list = (ps_api.copy_list)(blob);
            if !list.is_null() {
                if (api.cf_get_type_id)(list) == (api.cf_array_type_id)() {
                    let count = (api.cf_array_get_count)(list);
                    if count > 0 {
                        let ps = (api.cf_array_get_value)(list, 0);
                        let desc = (ps_api.get_desc)(blob, ps);
                        if !desc.is_null() && (api.cf_get_type_id)(desc) == (api.cf_dict_type_id)()
                        {
                            let cur = api.cf_i64((api.cf_dict_get_value)(desc, api.ps_cur_cap_key));
                            let max = api.cf_i64((api.cf_dict_get_value)(desc, api.ps_max_cap_key));
                            if let (Some(c), Some(m)) = (cur, max) {
                                if m > 0 && c >= 0 {
                                    let p =
                                        ((c as f64 / m as f64) * 100.0).round().clamp(0.0, 100.0)
                                            as u32;
                                    pct = Some(p);
                                    let charging = api
                                        .cf_bool((api.cf_dict_get_value)(
                                            desc,
                                            api.ps_is_charging_key,
                                        ))
                                        .unwrap_or(false);
                                    let st = if charging {
                                        "charging"
                                    } else if power_source == "battery" {
                                        "discharging"
                                    } else {
                                        "charged"
                                    };
                                    detail = format!("-InternalBattery-0\t{p}%; {st}");
                                }
                            }
                        }
                    }
                }
                (api.cf_release)(list);
            }
            (api.cf_release)(blob);
            Some((power_source, pct, detail))
        }
    }

    /// Native `< 0.1ms` kernel HID idle time in seconds via `IOHIDSystem` `"HIDIdleTime"`.
    /// Works reliably from LaunchAgents and during lock-screen Secure Input without WindowServer.
    pub fn hid_idle_secs_iokit() -> Option<f64> {
        let api = iokit_api()?;
        unsafe {
            let matching = (api.service_matching)(c"IOHIDSystem".as_ptr());
            if matching.is_null() {
                return None;
            }
            let service = (api.get_matching_service)(0, matching);
            if service == 0 {
                return None;
            }
            let prop = (api.create_cf_property)(service, api.hid_idle_key, std::ptr::null(), 0);
            let _ = (api.object_release)(service);
            if prop.is_null() {
                return None;
            }
            let ns = api.cf_u64_or_data(prop);
            (api.cf_release)(prop);
            ns.map(|n| (n as f64) / 1_000_000_000.0)
                .filter(|s| s.is_finite() && *s >= 0.0)
        }
    }

    /// Native `< 0.1ms` macOS console session lock & lock-timestamp check via `IORegistryGetRootEntry` -> `IOConsoleUsers`.
    fn console_user_lock_iokit() -> (Option<bool>, Option<f64>) {
        let Some(api) = iokit_api() else {
            return (None, None);
        };
        unsafe {
            let root = (api.get_root_entry)(0);
            if root == 0 {
                return (None, None);
            }
            let arr = (api.create_cf_property)(root, api.console_users_key, std::ptr::null(), 0);
            let _ = (api.object_release)(root);
            if arr.is_null() {
                return (None, None);
            }
            let mut locked_result = None;
            let mut locked_time = None;
            if (api.cf_get_type_id)(arr) == (api.cf_array_type_id)() {
                let count = (api.cf_array_get_count)(arr);
                let mut target_dict: *const libc::c_void = std::ptr::null();
                let dict_tid = (api.cf_dict_type_id)();
                for idx in 0..count {
                    let item = (api.cf_array_get_value)(arr, idx);
                    if item.is_null() || (api.cf_get_type_id)(item) != dict_tid {
                        continue;
                    }
                    if target_dict.is_null() {
                        target_dict = item;
                    }
                    let on_console = api
                        .cf_bool((api.cf_dict_get_value)(item, api.on_console_key))
                        .unwrap_or(false);
                    if on_console {
                        target_dict = item;
                        break;
                    }
                }
                if !target_dict.is_null() {
                    let locked_val = (api.cf_dict_get_value)(target_dict, api.screen_locked_key);
                    if let Some(locked) = api.cf_bool(locked_val) {
                        locked_result = Some(locked);
                        if locked {
                            let ts_val =
                                (api.cf_dict_get_value)(target_dict, api.screen_locked_time_key);
                            locked_time = api.cf_f64(ts_val).filter(|&v| v > 0.0);
                        }
                    } else {
                        let active_session = api
                            .cf_bool((api.cf_dict_get_value)(target_dict, api.on_console_key))
                            .unwrap_or(false)
                            || api
                                .cf_bool((api.cf_dict_get_value)(target_dict, api.login_done_key))
                                .unwrap_or(false);
                        if active_session {
                            locked_result = Some(false);
                        }
                    }
                }
            }
            (api.cf_release)(arr);
            (locked_result, locked_time)
        }
    }

    pub fn screen_locked_iokit() -> Option<bool> {
        console_user_lock_iokit().0
    }

    pub fn screen_locked_since_ts_iokit() -> Option<f64> {
        console_user_lock_iokit().1
    }

    #[repr(C)]
    struct MachTimebaseInfo {
        numer: u32,
        denom: u32,
    }

    extern "C" {
        fn mach_continuous_time() -> u64;
        fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
    }

    fn mach_ticks_to_secs(delta_ticks: u64) -> Option<f64> {
        static TIMEBASE: OnceLock<Option<(u32, u32)>> = OnceLock::new();
        let &(numer, denom) = TIMEBASE
            .get_or_init(|| {
                let mut info = MachTimebaseInfo { numer: 0, denom: 0 };
                let rc = unsafe { mach_timebase_info(&mut info) };
                (rc == 0 && info.numer > 0 && info.denom > 0).then_some((info.numer, info.denom))
            })
            .as_ref()?;
        let ns = (delta_ticks as u128).saturating_mul(numer as u128) / (denom as u128);
        let secs = (ns as f64) / 1_000_000_000.0;
        (secs.is_finite() && secs >= 0.0).then_some(secs)
    }

    /// Native `< 0.1ms` built-in display last power-on Unix epoch timestamp via Apple Silicon
    /// `AppleCLCD2` `"displayOnContinuousTimestamp"`. Returns `None` on Intel or when unavailable.
    pub fn builtin_display_on_ts_iokit(now_epoch_secs: f64) -> Option<f64> {
        if !now_epoch_secs.is_finite() || now_epoch_secs <= 0.0 {
            return None;
        }
        let api = iokit_api()?;
        unsafe {
            let clcd_match = (api.service_matching)(c"AppleCLCD2".as_ptr());
            if clcd_match.is_null() {
                return None;
            }
            let mut iter: u32 = 0;
            let rc = (api.get_matching_services)(0, clcd_match, &mut iter);
            if rc != 0 || iter == 0 {
                return None;
            }
            let now_ticks = mach_continuous_time();
            let mut latest_on_ticks: Option<u64> = None;
            loop {
                let entry = (api.iterator_next)(iter);
                if entry == 0 {
                    break;
                }
                let ext_prop =
                    (api.create_cf_property)(entry, api.external_key, std::ptr::null(), 0);
                let is_external = api.cf_bool(ext_prop) == Some(true);
                if !ext_prop.is_null() {
                    (api.cf_release)(ext_prop);
                }
                if !is_external {
                    let on_prop = (api.create_cf_property)(
                        entry,
                        api.display_on_cont_ts_key,
                        std::ptr::null(),
                        0,
                    );
                    if let Some(on_ticks) = api.cf_u64_or_data(on_prop) {
                        if on_ticks > 0 && on_ticks <= now_ticks {
                            latest_on_ticks =
                                Some(latest_on_ticks.map_or(on_ticks, |prev| prev.max(on_ticks)));
                        }
                    }
                    if !on_prop.is_null() {
                        (api.cf_release)(on_prop);
                    }
                }
                let _ = (api.object_release)(entry);
            }
            let _ = (api.object_release)(iter);
            let elapsed_secs = mach_ticks_to_secs(now_ticks.saturating_sub(latest_on_ticks?))?;
            let ts = now_epoch_secs - elapsed_secs;
            (ts.is_finite() && ts > 0.0).then_some(ts)
        }
    }

    /// Native `< 0.1ms` headless/non-WindowServer display power fallback via IOKit:
    /// - Apple Silicon: iterates internal `AppleCLCD2` display pipes (skipping `"external" == true`)
    ///   and reads `"IOMFBBrightnessLevel"` (`> 0` -> `Some(false)`, all `== 0` -> `Some(true)`).
    /// - Intel fallback: `IODisplayWrangler` `IOPowerManagement.DevicePowerState < 4`.
    pub fn display_asleep_iokit() -> Option<bool> {
        let api = iokit_api()?;
        unsafe {
            let clcd_match = (api.service_matching)(c"AppleCLCD2".as_ptr());
            if !clcd_match.is_null() {
                let mut iter: u32 = 0;
                let rc = (api.get_matching_services)(0, clcd_match, &mut iter);
                if rc == 0 && iter != 0 {
                    let mut saw_internal = false;
                    let mut any_active = false;
                    loop {
                        let entry = (api.iterator_next)(iter);
                        if entry == 0 {
                            break;
                        }
                        let ext_prop =
                            (api.create_cf_property)(entry, api.external_key, std::ptr::null(), 0);
                        let is_external = api.cf_bool(ext_prop) == Some(true);
                        if !ext_prop.is_null() {
                            (api.cf_release)(ext_prop);
                        }
                        if !is_external {
                            let bright_prop = (api.create_cf_property)(
                                entry,
                                api.iomfb_brightness_key,
                                std::ptr::null(),
                                0,
                            );
                            if let Some(level) = api.cf_i64(bright_prop) {
                                if level > 0 {
                                    saw_internal = true;
                                    any_active = true;
                                } else if level == 0 {
                                    saw_internal = true;
                                }
                            }
                            if !bright_prop.is_null() {
                                (api.cf_release)(bright_prop);
                            }
                        }
                        let _ = (api.object_release)(entry);
                    }
                    let _ = (api.object_release)(iter);
                    if any_active {
                        return Some(false);
                    }
                    if saw_internal {
                        return Some(true);
                    }
                }
            }

            let wrangler_match = (api.service_matching)(c"IODisplayWrangler".as_ptr());
            if wrangler_match.is_null() {
                return None;
            }
            let wrangler = (api.get_matching_service)(0, wrangler_match);
            if wrangler == 0 {
                return None;
            }
            let pm = (api.create_cf_property)(wrangler, api.io_pm_key, std::ptr::null(), 0);
            let _ = (api.object_release)(wrangler);
            if pm.is_null() {
                return None;
            }
            let mut asleep = None;
            if (api.cf_get_type_id)(pm) == (api.cf_dict_type_id)() {
                let state = api
                    .cf_i64((api.cf_dict_get_value)(pm, api.dev_power_key))
                    .or_else(|| api.cf_i64((api.cf_dict_get_value)(pm, api.cur_power_key)));
                if let Some(s) = state {
                    asleep = Some(s < 4);
                }
            }
            (api.cf_release)(pm);
            asleep
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct SmcKeyInfo {
        size: u32,
        data_type: u32,
        attributes: u8,
        _padding: [u8; 3],
    }

    #[repr(C)]
    #[derive(Default)]
    struct SmcKeyData {
        key: u32,
        version: [u8; 6],
        _version_padding: [u8; 2],
        power_limits: [u32; 4],
        key_info: SmcKeyInfo,
        result: u8,
        status: u8,
        command: u8,
        _command_padding: u8,
        data32: u32,
        bytes: [u8; 32],
    }

    fn decode_smc_temp(data_type: [u8; 4], size: u32, bytes: &[u8; 32]) -> Option<f64> {
        let val = match (&data_type, size) {
            (b"flt ", 4) => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64,
            (b"sp78", 2) => i16::from_be_bytes([bytes[0], bytes[1]]) as f64 / 256.0,
            (b"fpe2", 2) => (u16::from_be_bytes([bytes[0], bytes[1]]) >> 2) as f64,
            (b"ui8 ", 1) => bytes[0] as f64,
            _ => return None,
        };
        (val.is_finite() && (15.0..=115.0).contains(&val)).then_some(val)
    }

    unsafe fn smc_temperature_fallback(api: &IoKitApi) -> Option<f64> {
        const SMC_READ_SELECTOR: u32 = 2;
        const SMC_CMD_READ_KEYINFO: u8 = 9;
        const SMC_CMD_READ_BYTES: u8 = 5;

        let smc = api.smc_api.as_ref()?;
        let matching = (api.service_matching)(c"AppleSMC".as_ptr());
        if matching.is_null() {
            return None;
        }
        let service = (api.get_matching_service)(0, matching);
        if service == 0 {
            return None;
        }
        let mut conn: u32 = 0;
        let rc = (smc.service_open)(service, *smc.mach_task_self_ptr, 0, &mut conn);
        let _ = (api.object_release)(service);
        if rc != 0 || conn == 0 {
            return None;
        }

        let mut sum = 0.0;
        let mut count = 0u32;
        let struct_size = std::mem::size_of::<SmcKeyData>();
        for key_bytes in [b"Tp09", b"Tp0T", b"TW0P", b"TC0P"] {
            let mut req = SmcKeyData {
                key: u32::from_be_bytes(*key_bytes),
                command: SMC_CMD_READ_KEYINFO,
                ..SmcKeyData::default()
            };
            let mut info_resp = SmcKeyData::default();
            let mut out_size = struct_size;
            let info_rc = (smc.call_struct)(
                conn,
                SMC_READ_SELECTOR,
                (&raw const req).cast(),
                struct_size,
                (&raw mut info_resp).cast(),
                &mut out_size,
            );
            if info_rc != 0 || out_size != struct_size || info_resp.result != 0 {
                continue;
            }
            req.key_info.size = info_resp.key_info.size;
            req.command = SMC_CMD_READ_BYTES;
            let mut data_resp = SmcKeyData::default();
            out_size = struct_size;
            let data_rc = (smc.call_struct)(
                conn,
                SMC_READ_SELECTOR,
                (&raw const req).cast(),
                struct_size,
                (&raw mut data_resp).cast(),
                &mut out_size,
            );
            if data_rc != 0 || out_size != struct_size || data_resp.result != 0 {
                continue;
            }
            if let Some(c) = decode_smc_temp(
                info_resp.key_info.data_type.to_be_bytes(),
                info_resp.key_info.size,
                &data_resp.bytes,
            ) {
                sum += c;
                count += 1;
            }
        }
        let _ = (smc.service_close)(conn);
        (count > 0).then(|| round1(sum / count as f64))
    }

    unsafe fn smart_battery_temperature_fallback(api: &IoKitApi) -> Option<f64> {
        let mut service = {
            let m = (api.service_name_matching)(c"AppleSmartBattery".as_ptr());
            if m.is_null() {
                0
            } else {
                (api.get_matching_service)(0, m)
            }
        };
        if service == 0 {
            let m = (api.service_matching)(c"AppleSmartBattery".as_ptr());
            if !m.is_null() {
                service = (api.get_matching_service)(0, m);
            }
        }
        if service == 0 {
            return None;
        }
        let mut temp_c = None;
        for key in [api.batt_temp_key, api.virt_temp_key] {
            let prop = (api.create_cf_property)(service, key, std::ptr::null(), 0);
            if !prop.is_null() {
                if let Some(raw) = api.cf_i64(prop) {
                    let c = raw as f64 / 100.0;
                    if (15.0..=115.0).contains(&c) {
                        temp_c = Some(round1(c));
                    }
                }
                (api.cf_release)(prop);
            }
            if temp_c.is_some() {
                break;
            }
        }
        let _ = (api.object_release)(service);
        temp_c
    }

    /// Native `< 0.3ms` real-time SoC / die temperature (°C, rounded to `0.1°C`):
    /// 1. `IOHIDEventSystemClient` (`0xff00` / `0x0005` Apple Silicon die/PMU sensors in `15.0..=115.0°C`)
    /// 2. SMC read-only temperature keys (`Tp09`, `Tp0T`, `TW0P`, `TC0P`)
    /// 3. `AppleSmartBattery` `Temperature / 100.0` °C
    pub fn temperature_c_iokit() -> Option<f64> {
        const K_IOHID_EVENT_TYPE_TEMPERATURE: i64 = 15;
        const K_IOHID_EVENT_FIELD_TEMP_LEVEL: u32 = (K_IOHID_EVENT_TYPE_TEMPERATURE as u32) << 16;

        let api = iokit_api()?;
        unsafe {
            if let Some(ref hid) = api.hid_api {
                let client = (hid.create_client)(std::ptr::null());
                if !client.is_null() {
                    (hid.set_matching)(client, hid.matching_dict);
                    let services = (hid.copy_services)(client);
                    let mut die_sum = 0.0;
                    let mut die_cnt = 0u32;
                    let mut pmu_sum = 0.0;
                    let mut pmu_cnt = 0u32;
                    let mut non_batt_sum = 0.0;
                    let mut non_batt_cnt = 0u32;
                    let mut any_sum = 0.0;
                    let mut any_cnt = 0u32;

                    if !services.is_null() {
                        if (api.cf_get_type_id)(services) == (api.cf_array_type_id)() {
                            let count = (api.cf_array_get_count)(services);
                            for idx in 0..count {
                                let svc = (api.cf_array_get_value)(services, idx);
                                if svc.is_null() {
                                    continue;
                                }
                                let ev =
                                    (hid.copy_event)(svc, K_IOHID_EVENT_TYPE_TEMPERATURE, 0, 0);
                                if ev.is_null() {
                                    continue;
                                }
                                let val = (hid.get_float)(ev, K_IOHID_EVENT_FIELD_TEMP_LEVEL);
                                (api.cf_release)(ev);
                                if !val.is_finite() || !(15.0..=115.0).contains(&val) {
                                    continue;
                                }
                                any_sum += val;
                                any_cnt += 1;

                                let prod_cf = (hid.copy_property)(svc, api.product_key);
                                let prod_low = api
                                    .cf_string(prod_cf)
                                    .map(|s| s.to_ascii_lowercase())
                                    .unwrap_or_default();
                                if !prod_cf.is_null() {
                                    (api.cf_release)(prod_cf);
                                }
                                let is_batt =
                                    prod_low.contains("battery") || prod_low.contains("gas gauge");
                                if !is_batt {
                                    non_batt_sum += val;
                                    non_batt_cnt += 1;
                                    if prod_low.contains("tdie") || prod_low.contains("soc") {
                                        die_sum += val;
                                        die_cnt += 1;
                                    } else if prod_low.contains("pmu") {
                                        pmu_sum += val;
                                        pmu_cnt += 1;
                                    }
                                }
                            }
                        }
                        (api.cf_release)(services);
                    }
                    (api.cf_release)(client);

                    if die_cnt > 0 {
                        return Some(round1(die_sum / die_cnt as f64));
                    }
                    if pmu_cnt > 0 {
                        return Some(round1(pmu_sum / pmu_cnt as f64));
                    }
                    if non_batt_cnt > 0 {
                        return Some(round1(non_batt_sum / non_batt_cnt as f64));
                    }
                    if any_cnt > 0 {
                        return Some(round1(any_sum / any_cnt as f64));
                    }
                }
            }

            if let Some(smc_t) = smc_temperature_fallback(api) {
                return Some(smc_t);
            }
            smart_battery_temperature_fallback(api)
        }
    }
}

type LidProbe = (String, String, bool);
type PowerProbe = (String, Option<u32>, String);
type ThermalProbe = (String, String, Option<u32>);

struct ProbeSources {
    lid: fn() -> Option<LidProbe>,
    power: fn() -> Option<PowerProbe>,
    thermal: fn() -> Option<ThermalProbe>,
    low_power: fn() -> Option<String>,
    temperature_c: fn() -> Option<f64>,
    screen_locked: fn() -> Option<bool>,
    display_asleep: fn() -> Option<bool>,
}

const PROBE_SOURCES: ProbeSources = ProbeSources {
    lid: probe_lid,
    power: probe_power,
    thermal: probe_thermal,
    low_power: probe_low_power,
    temperature_c: probe_temperature_c,
    screen_locked: probe_screen_locked,
    display_asleep: probe_display_asleep,
};

#[derive(Default)]
pub struct MacOsProbeBackend {
    lid: ProbeCache<Option<LidProbe>>,
    power: ProbeCache<Option<PowerProbe>>,
    thermal: ProbeCache<Option<ThermalProbe>>,
    low_power: ProbeCache<Option<String>>,
    temperature_c: ProbeCache<Option<f64>>,
}

#[cfg(any(test, feature = "test-mocks"))]
fn mock_value(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.trim().is_empty())
}

fn probe_lid_from_ioreg(ok: bool, out: &str) -> Option<LidProbe> {
    if !ok {
        return None;
    }
    let (lid, causes_sleep) = parse_ioreg_clamshell(out);
    // Desktop Macs (Mac mini, Mac Studio, iMac, Mac Pro) return valid IOPMrootDomain output
    // without an AppleClamshellState property; treat that as sensor-absent rather than degraded.
    let valid_domain = out.contains("IOPMrootDomain");
    let has_clamshell_key = out.contains("\"AppleClamshellState\"");
    let sensor_absent = valid_domain && !has_clamshell_key && lid == "unknown";
    Some((lid, causes_sleep, sensor_absent))
}

fn probe_lid() -> Option<LidProbe> {
    #[cfg(any(test, feature = "test-mocks"))]
    if let Some(mock) = mock_value("MAC_CLAMSHELL_MOCK_LID") {
        let trimmed = mock.trim();
        let sensor_absent = trimmed.eq_ignore_ascii_case("desktop");
        let lid = if sensor_absent {
            "unknown".to_string()
        } else {
            trimmed.to_string()
        };
        return Some((lid, "unknown".to_string(), sensor_absent));
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(fast) = native::lid_probe_iokit() {
            if fast.0 != "unknown" || fast.2 {
                return Some(fast);
            }
        }
        let (ok, out) = run_cmd_timeout(
            "/usr/sbin/ioreg",
            &["-r", "-c", "IOPMrootDomain", "-d", "1", "-w", "0"],
            CMD_TIMEOUT_MS,
        );
        probe_lid_from_ioreg(ok, &out)
    }
    #[cfg(not(target_os = "macos"))]
    None
}

fn probe_power() -> Option<PowerProbe> {
    #[cfg(any(test, feature = "test-mocks"))]
    if let Some(mock) = mock_value("MAC_CLAMSHELL_MOCK_POWER") {
        let pct = mock_value("MAC_CLAMSHELL_MOCK_BATT").and_then(|v| v.trim().parse().ok());
        return Some((mock, pct, String::new()));
    }
    #[cfg(target_os = "macos")]
    if let Some(fast) = native::power_probe_iokit() {
        return Some(fast);
    }
    let (ok, out) = probe_pmset(&["-g", "batt"])?;
    ok.then(|| parse_pmset_batt(&out))
}

#[cfg(any(test, feature = "test-mocks"))]
fn mock_thermal() -> Option<ThermalProbe> {
    let therm = mock_value("MAC_CLAMSHELL_MOCK_THERM");
    let pressure = mock_value("MAC_CLAMSHELL_MOCK_THERMAL_PRESSURE");
    (therm.is_some() || pressure.is_some())
        .then(|| resolve_thermal_status(therm.as_deref(), pressure.as_deref(), None, ""))
}

fn sample_thermal_sources(
    darwin_pressure: Option<&str>,
    pmset_res: Option<(bool, String)>,
) -> Option<ThermalProbe> {
    let pmset_out = match pmset_res {
        Some((true, ref out)) => out.as_str(),
        _ => "",
    };
    if darwin_pressure.is_none() && pmset_out.is_empty() {
        return None;
    }
    Some(resolve_thermal_status(
        None,
        None,
        darwin_pressure,
        pmset_out,
    ))
}

fn probe_thermal() -> Option<ThermalProbe> {
    #[cfg(any(test, feature = "test-mocks"))]
    if let Some(mock) = mock_thermal() {
        return Some(mock);
    }
    // On Apple Silicon, Darwin `com.apple.system.thermalpressurelevel` is authoritative (<0.01ms)
    // and `pmset -g therm` never emits Intel XCPM `CPU_Speed_Limit`. Only spawn `pmset -g therm`
    // on x86_64 or when Darwin notify is unavailable.
    let darwin = native_thermal_pressure();
    if cfg!(target_arch = "aarch64") && darwin.is_some() {
        return sample_thermal_sources(darwin, None);
    }
    let pmset = probe_pmset(&["-g", "therm"]);
    sample_thermal_sources(darwin, pmset)
}

fn probe_temperature_c() -> Option<f64> {
    #[cfg(any(test, feature = "test-mocks"))]
    {
        if let Some(mock) = mock_value("MAC_CLAMSHELL_MOCK_TEMP_C") {
            let trimmed = mock.trim();
            if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("unavailable") {
                return None;
            }
            return trimmed
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && (15.0..=115.0).contains(v))
                .map(round1);
        }
        if mock_host_enabled() {
            return Some(41.8);
        }
    }
    #[cfg(target_os = "macos")]
    {
        native::temperature_c_iokit()
    }
    #[cfg(not(target_os = "macos"))]
    None
}

fn probe_screen_locked() -> Option<bool> {
    #[cfg(any(test, feature = "test-mocks"))]
    {
        if let Some(mock) = mock_value("MAC_CLAMSHELL_MOCK_SCREEN_LOCKED") {
            return parse_bool_token(&mock);
        }
        if mock_host_enabled() {
            return Some(false);
        }
    }
    #[cfg(target_os = "macos")]
    {
        native::screen_locked_iokit().or_else(super::display_ffi::session_is_locked_fast)
    }
    #[cfg(not(target_os = "macos"))]
    None
}

fn probe_hid_idle_secs() -> Option<f64> {
    #[cfg(any(test, feature = "test-mocks"))]
    {
        if let Some(mock) = mock_value("MAC_CLAMSHELL_MOCK_HID_IDLE_SECS") {
            let trimmed = mock.trim();
            if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("unavailable") {
                return None;
            }
            return trimmed
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0);
        }
        if mock_host_enabled() {
            return Some(0.0);
        }
    }
    #[cfg(target_os = "macos")]
    {
        native::hid_idle_secs_iokit().or_else(super::display_ffi::hid_idle_secs_cg_fast)
    }
    #[cfg(not(target_os = "macos"))]
    None
}

fn probe_screen_locked_since_ts() -> Option<f64> {
    #[cfg(any(test, feature = "test-mocks"))]
    if mock_host_enabled() || mock_value("MAC_CLAMSHELL_MOCK_SCREEN_LOCKED").is_some() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        native::screen_locked_since_ts_iokit()
            .or_else(super::display_ffi::session_locked_since_ts_fast)
    }
    #[cfg(not(target_os = "macos"))]
    None
}

fn probe_builtin_display_on_ts(now_epoch_secs: f64) -> Option<f64> {
    #[cfg(any(test, feature = "test-mocks"))]
    if mock_host_enabled() || mock_value("MAC_CLAMSHELL_MOCK_DISPLAY").is_some() {
        let _ = now_epoch_secs;
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        native::builtin_display_on_ts_iokit(now_epoch_secs)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = now_epoch_secs;
        None
    }
}

fn probe_display_asleep() -> Option<bool> {
    #[cfg(any(test, feature = "test-mocks"))]
    {
        if let Some(mock) = mock_value("MAC_CLAMSHELL_MOCK_DISPLAY_ASLEEP") {
            return parse_bool_token(&mock);
        }
        if let Some(disp_mock) = mock_value("MAC_CLAMSHELL_MOCK_DISPLAY") {
            match disp_mock.trim().to_ascii_lowercase().as_str() {
                "asleep" => return Some(true),
                "builtin" | "docked" => {
                    let closed = mock_value("MAC_CLAMSHELL_MOCK_LID")
                        .is_some_and(|l| l.trim() == "closed" && disp_mock.trim() != "docked");
                    return Some(closed);
                }
                _ => {}
            }
        }
        if mock_host_enabled() {
            return Some(false);
        }
    }
    #[cfg(all(target_os = "macos", not(test)))]
    {
        use super::display_ffi::{DisplayBackend, MacOsDisplayBackend};
        let disp = MacOsDisplayBackend;
        let (builtins, externals) = disp.get_displays();
        if !builtins.is_empty() || !externals.is_empty() {
            let mut all_known = true;
            for &id in builtins.iter().chain(&externals) {
                match disp.is_asleep(id) {
                    Some(true) => {}
                    Some(false) => return Some(false),
                    None => all_known = false,
                }
            }
            if all_known {
                return Some(true);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        native::display_asleep_iokit()
    }
    #[cfg(not(target_os = "macos"))]
    None
}

fn native_thermal_pressure() -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    {
        native::thermal_pressure_level()
    }
    #[cfg(not(target_os = "macos"))]
    None
}

#[cfg(any(test, feature = "test-mocks"))]
fn mock_host_enabled() -> bool {
    std::env::var("MAC_CLAMSHELL_MOCK_HOST").ok().as_deref() == Some("1")
}

fn probe_low_power() -> Option<String> {
    #[cfg(any(test, feature = "test-mocks"))]
    if mock_host_enabled() {
        return Some("0".to_string());
    }
    let (ok, out) = probe_pmset(&["-g"])?;
    ok.then(|| parse_low_power_mode(&out))
}

fn probe_pmset(args: &[&str]) -> Option<(bool, String)> {
    cfg!(target_os = "macos").then(|| run_cmd_timeout("/usr/bin/pmset", args, CMD_TIMEOUT_MS))
}

impl MacOsProbeBackend {
    fn compute_static_host() -> StaticHostInfo {
        #[cfg(target_os = "macos")]
        {
            let total = native::sysctl_u64("hw.ncpu")
                .or_else(|| native::sysctl_u64("hw.logicalcpu"))
                .unwrap_or(4)
                .max(1) as u32;
            let p_cores = native::sysctl_u64("hw.perflevel0.logicalcpu").unwrap_or(0) as u32;
            let raw_e = native::sysctl_u64("hw.perflevel1.logicalcpu").unwrap_or(0) as u32;
            let cpu_topology = build_cpu_topology(total, p_cores, raw_e);
            let default_chip = if cfg!(target_arch = "x86_64") {
                "Intel Mac"
            } else {
                "Apple Silicon"
            };
            StaticHostInfo {
                hostname: native::hostname(),
                chip: native::sysctl_string("machdep.cpu.brand_string")
                    .unwrap_or_else(|| default_chip.to_string()),
                macos_version: native::sysctl_string("kern.osproductversion")
                    .unwrap_or_else(|| "macOS".to_string()),
                cpu_topology,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            StaticHostInfo {
                hostname: "host".to_string(),
                chip: "unknown".to_string(),
                macos_version: std::env::consts::OS.to_string(),
                cpu_topology: CpuTopology {
                    total: 4,
                    performance_cores: 0,
                    efficiency_cores: 0,
                },
            }
        }
    }
}

impl ProbeBackend for MacOsProbeBackend {
    fn static_host(&self) -> StaticHostInfo {
        static HOST: OnceLock<StaticHostInfo> = OnceLock::new();
        #[cfg(any(test, feature = "test-mocks"))]
        let mut base = HOST.get_or_init(Self::compute_static_host).clone();
        #[cfg(not(any(test, feature = "test-mocks")))]
        let base = HOST.get_or_init(Self::compute_static_host).clone();
        #[cfg(any(test, feature = "test-mocks"))]
        if let Ok(mock_topo) = std::env::var("MAC_CLAMSHELL_MOCK_TOPOLOGY") {
            let trimmed = mock_topo.trim();
            if let Some(rest) = trimmed.strip_prefix("intel:") {
                if let Ok(cores) = rest.parse::<u32>() {
                    base.chip = "Intel Core i9".to_string();
                    base.cpu_topology = build_cpu_topology(cores, 0, 0);
                }
            } else if let Some(rest) = trimmed.strip_prefix("as:") {
                let parts: Vec<u32> = rest.split(':').filter_map(|p| p.parse().ok()).collect();
                if parts.len() == 2 {
                    base.chip = "Apple Silicon".to_string();
                    base.cpu_topology = build_cpu_topology(parts[0] + parts[1], parts[0], parts[1]);
                }
            }
        }
        base
    }

    fn lid_closed_fast(&self) -> Option<bool> {
        #[cfg(any(test, feature = "test-mocks"))]
        if let Ok(mock) = std::env::var("MAC_CLAMSHELL_MOCK_LID") {
            return match mock.trim() {
                "closed" => Some(true),
                "open" => Some(false),
                _ => None,
            };
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(res) = native::lid_closed_iokit() {
                return res;
            }
            let (ok, out) = run_cmd_timeout(
                "/usr/sbin/ioreg",
                &["-r", "-c", "IOPMrootDomain", "-d", "1", "-w", "0"],
                CMD_TIMEOUT_MS,
            );
            if !ok {
                return None;
            }
            let (lid, _) = parse_ioreg_clamshell(&out);
            match lid.as_str() {
                "closed" => Some(true),
                "open" => Some(false),
                _ => None,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    fn thermal_pressure_fast(&self) -> String {
        #[cfg(any(test, feature = "test-mocks"))]
        if let Some((_, pressure, _)) = mock_thermal() {
            return pressure;
        }
        native_thermal_pressure().unwrap_or("unknown").to_string()
    }

    fn screen_locked_fast(&self) -> Option<bool> {
        probe_screen_locked()
    }

    fn hid_idle_secs_fast(&self) -> Option<f64> {
        probe_hid_idle_secs()
    }

    fn screen_locked_since_ts_fast(&self) -> Option<f64> {
        probe_screen_locked_since_ts()
    }

    fn builtin_display_on_ts_fast(&self, now_epoch_secs: f64) -> Option<f64> {
        probe_builtin_display_on_ts(now_epoch_secs)
    }

    fn probe_hardware(&self) -> HardwareProbe {
        self.collect_sources(false, false, &PROBE_SOURCES)
    }

    fn probe_hardware_fresh(&self) -> HardwareProbe {
        self.collect_sources(true, true, &PROBE_SOURCES)
    }

    fn probe_hardware_live_fast(&self) -> HardwareProbe {
        self.collect_sources(true, false, &PROBE_SOURCES)
    }
}

impl MacOsProbeBackend {
    fn collect_sources(
        &self,
        fresh_fast: bool,
        fresh_slow: bool,
        sources: &ProbeSources,
    ) -> HardwareProbe {
        let lid = self
            .lid
            .sample(Duration::from_millis(1500), fresh_fast, sources.lid);
        let power = self
            .power
            .sample(Duration::from_secs(4), fresh_fast, sources.power);
        let thermal = self
            .thermal
            .sample(Duration::from_secs(4), fresh_fast, sources.thermal);
        let low_power =
            self.low_power
                .sample(Duration::from_secs(20), fresh_slow, sources.low_power);
        let temperature_c = self.temperature_c.sample(
            Duration::from_millis(1500),
            fresh_fast,
            sources.temperature_c,
        );
        let screen_locked = (sources.screen_locked)();
        let display_asleep = (sources.display_asleep)();

        let unknown = || "unknown".to_string();
        let (lid_state, clamshell_causes_sleep, lid_sensor_absent) =
            lid.unwrap_or_else(|| (unknown(), unknown(), false));
        let (power_source, battery_pct, battery_detail) =
            power.unwrap_or_else(|| (unknown(), None, String::new()));
        let (thermal_state, thermal_pressure, cpu_speed_limit_pct) =
            thermal.unwrap_or_else(|| (unknown(), unknown(), None));
        let low_power_mode = low_power.unwrap_or_else(unknown);
        let lid_degraded = lid_state == "unknown" && !lid_sensor_absent;
        let degraded = lid_degraded
            || power_source == "unknown"
            || thermal_state == "unknown"
            || thermal_pressure == "unknown"
            || low_power_mode == "unknown";

        #[cfg(target_os = "macos")]
        let (memory, load_avg, uptime_seconds) = {
            #[cfg(any(test, feature = "test-mocks"))]
            let use_mock = mock_host_enabled();
            #[cfg(not(any(test, feature = "test-mocks")))]
            let use_mock = false;
            if use_mock {
                (
                    MemorySummary {
                        total_gb: 32.0,
                        used_gb: 14.4,
                        compressed_gb: 1.2,
                        used_pct: 45,
                    },
                    [1.2, 1.05, 0.95],
                    7200,
                )
            } else {
                (
                    native::memory_summary(),
                    native::load_avg(),
                    native::uptime_seconds(),
                )
            }
        };
        #[cfg(not(target_os = "macos"))]
        let (memory, load_avg, uptime_seconds) = (
            MemorySummary {
                total_gb: 0.0,
                used_gb: 0.0,
                compressed_gb: 0.0,
                used_pct: 0,
            },
            [0.0, 0.0, 0.0],
            0,
        );

        HardwareProbe {
            lid_state,
            clamshell_causes_sleep,
            power_source,
            battery_pct,
            battery_detail,
            thermal_state,
            thermal_pressure,
            temperature_c,
            screen_locked,
            display_asleep,
            cpu_speed_limit_pct,
            low_power_mode,
            memory,
            load_avg,
            uptime_seconds,
            degraded,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_probe_sources_expire_independently_and_fresh_bypasses_each() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static CALLS: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];
        let sources = ProbeSources {
            lid: || {
                CALLS[0].fetch_add(1, Ordering::Relaxed);
                Some(("open".into(), "no".into(), false))
            },
            power: || {
                CALLS[1].fetch_add(1, Ordering::Relaxed);
                Some(("ac".into(), Some(82), String::new()))
            },
            thermal: || {
                CALLS[2].fetch_add(1, Ordering::Relaxed);
                Some(resolve_thermal_status(None, None, Some("nominal"), ""))
            },
            low_power: || {
                CALLS[3].fetch_add(1, Ordering::Relaxed);
                Some("0".into())
            },
            temperature_c: || {
                CALLS[4].fetch_add(1, Ordering::Relaxed);
                Some(41.8)
            },
            screen_locked: || {
                CALLS[5].fetch_add(1, Ordering::Relaxed);
                Some(false)
            },
            display_asleep: || {
                CALLS[6].fetch_add(1, Ordering::Relaxed);
                Some(false)
            },
        };
        let counts = || std::array::from_fn(|i| CALLS[i].load(Ordering::Relaxed));
        let backend = MacOsProbeBackend::default();
        for _ in 0..5 {
            let hardware = backend.collect_sources(false, false, &sources);
            assert_eq!(hardware.lid_state, "open");
            assert_eq!(hardware.power_source, "ac");
            assert_eq!(hardware.thermal_pressure, "nominal");
            assert_eq!(hardware.temperature_c, Some(41.8));
            assert_eq!(hardware.screen_locked, Some(false));
            assert_eq!(hardware.display_asleep, Some(false));
            assert_eq!(hardware.low_power_mode, "0");
            assert!(!hardware.degraded);
        }
        assert_eq!(counts(), [1, 1, 1, 1, 1, 5, 5]);

        let age = |at: &mut Instant| *at -= Duration::from_secs(5);
        age(&mut backend.lid.0.lock().unwrap().as_mut().unwrap().0);
        age(&mut backend.power.0.lock().unwrap().as_mut().unwrap().0);
        age(&mut backend.thermal.0.lock().unwrap().as_mut().unwrap().0);
        age(&mut backend.low_power.0.lock().unwrap().as_mut().unwrap().0);
        age(&mut backend.temperature_c.0.lock().unwrap().as_mut().unwrap().0);
        backend.collect_sources(false, false, &sources);
        assert_eq!(counts(), [2, 2, 2, 1, 2, 6, 6]);

        backend.collect_sources(true, true, &sources);
        assert_eq!(counts(), [3, 3, 3, 2, 3, 7, 7]);
    }

    #[test]
    fn thermal_failure_and_unknown_probes_degrade_while_preserving_independent_signals() {
        // Independent thermal sampling: pmset failure must still preserve Darwin serious pressure
        assert_eq!(
            sample_thermal_sources(Some("serious"), Some((false, String::new()))),
            Some(("warn".to_string(), "serious".to_string(), None))
        );
        assert_eq!(
            sample_thermal_sources(None, Some((false, String::new()))),
            None
        );

        let mut sources = ProbeSources {
            lid: || Some(("open".into(), "yes".into(), false)),
            power: || Some(("ac".into(), Some(75), String::new())),
            thermal: || None,
            low_power: || Some("0".into()),
            temperature_c: || Some(42.3),
            screen_locked: || Some(true),
            display_asleep: || Some(true),
        };
        let backend = MacOsProbeBackend::default();
        let assert_unknown = |probe: HardwareProbe| {
            assert_eq!(probe.thermal_state, "unknown");
            assert_eq!(probe.thermal_pressure, "unknown");
            assert_eq!(probe.cpu_speed_limit_pct, None);
            assert_eq!(probe.temperature_c, Some(42.3));
            assert_eq!(probe.screen_locked, Some(true));
            assert_eq!(probe.display_asleep, Some(true));
            assert!(probe.degraded);
        };
        assert_unknown(backend.collect_sources(false, false, &sources));
        sources.thermal = || {
            Some(resolve_thermal_status(
                None,
                None,
                None,
                "unexpected output",
            ))
        };
        assert_unknown(backend.collect_sources(true, true, &sources));

        // Parsed "unknown" strings for lid/power/low_power must mark degraded: true
        sources.thermal = || Some(resolve_thermal_status(None, None, Some("nominal"), ""));
        sources.lid = || Some(("unknown".into(), "unknown".into(), false));
        assert!(backend.collect_sources(true, true, &sources).degraded);

        // Desktop Mac with valid IOPMrootDomain output lacking AppleClamshellState is NOT degraded
        sources.lid = || probe_lid_from_ioreg(true, "+-o IOPMrootDomain  <class IOPMrootDomain>");
        let desktop = backend.collect_sources(true, true, &sources);
        assert_eq!(desktop.lid_state, "unknown");
        assert!(!desktop.degraded);

        sources.power = || Some(("unknown".into(), None, String::new()));
        assert!(backend.collect_sources(true, true, &sources).degraded);

        sources.power = || Some(("ac".into(), None, String::new()));
        sources.low_power = || Some("unknown".into());
        assert!(backend.collect_sources(true, true, &sources).degraded);
    }

    #[test]
    fn parsers_thermal_ffi_and_topology_handle_apple_silicon_and_intel() {
        let ioreg = r#"
      "AppleClamshellCausesSleep" = No
      "AppleClamshellState" = Yes
"#;
        assert_eq!(
            parse_ioreg_clamshell(ioreg),
            ("closed".to_string(), "no".to_string())
        );

        let batt = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1)\t93%; discharging; 8:30 remaining present: true\n";
        let (src, pct, detail) = parse_pmset_batt(batt);
        assert_eq!(src, "battery");
        assert_eq!(pct, Some(93));
        assert!(detail.starts_with("-InternalBattery-0"));

        // Apple Silicon pmset -g therm omits CPU_Speed_Limit -> None (never fake 100%)
        let as_therm = "Note: No thermal warning level has been recorded\nNote: No CPU power status has been recorded\n";
        assert_eq!(parse_pmset_therm(as_therm), ("ok".to_string(), None));

        // Intel XCPM pmset -g therm reports CPU_Speed_Limit
        let intel_therm = "CPU_Speed_Limit = 72\nCPU_Scheduler_Limit = 100\n";
        assert_eq!(
            parse_pmset_therm(intel_therm),
            ("warn".to_string(), Some(72))
        );

        // Darwin thermalpressurelevel mapping + combined resolution
        assert_eq!(map_darwin_thermal_level(0), "nominal");
        assert_eq!(map_darwin_thermal_level(1), "fair");
        assert_eq!(map_darwin_thermal_level(2), "serious");
        assert_eq!(map_darwin_thermal_level(3), "critical");

        assert_eq!(
            resolve_thermal_status(None, None, Some("serious"), as_therm),
            ("warn".to_string(), "serious".to_string(), None)
        );
        assert_eq!(
            resolve_thermal_status(None, None, Some("fair"), as_therm),
            ("ok".to_string(), "fair".to_string(), None)
        );

        // Intel homogeneous vs Apple Silicon heterogeneous topology
        let intel = build_cpu_topology(16, 0, 0);
        assert_eq!(intel.total, 16);
        assert_eq!(intel.performance_cores, 0);
        assert_eq!(intel.efficiency_cores, 0);

        let m3 = build_cpu_topology(14, 10, 4);
        assert_eq!(m3.total, 14);
        assert_eq!(m3.performance_cores, 10);
        assert_eq!(m3.efficiency_cores, 4);

        #[cfg(target_os = "macos")]
        {
            let lvl = native::thermal_pressure_level();
            assert!(
                matches!(lvl, Some("nominal" | "fair" | "serious" | "critical")),
                "expected Darwin com.apple.system.thermalpressurelevel, got {lvl:?}"
            );
            // Verify native IOKit AppleClamshellState FFI matches `ioreg` cleanly (MacBooks & desktop Macs).
            let iokit_lid = native::lid_closed_iokit();
            assert!(
                iokit_lid.is_some(),
                "expected native IOKit IOPMrootDomain query to succeed"
            );
            let (ok, out) = run_cmd_timeout(
                "/usr/sbin/ioreg",
                &["-r", "-c", "IOPMrootDomain", "-d", "1", "-w", "0"],
                CMD_TIMEOUT_MS,
            );
            if ok {
                let (lid_str, _) = parse_ioreg_clamshell(&out);
                let expected = match lid_str.as_str() {
                    "closed" => Some(true),
                    "open" => Some(false),
                    _ => None,
                };
                assert_eq!(iokit_lid.unwrap(), expected);
            }
            let locked = native::screen_locked_iokit();
            assert!(
                locked.is_some(),
                "expected IOConsoleUsers CGSSessionScreenIsLocked query to return Some(bool)"
            );
            let hid_idle = native::hid_idle_secs_iokit();
            assert!(
                hid_idle.is_some_and(|s| s.is_finite() && s >= 0.0),
                "expected IOHIDSystem HIDIdleTime query to return non-negative finite seconds, got {hid_idle:?}"
            );
            if let Some(s) = crate::platform::display_ffi::hid_idle_secs_cg_fast() {
                assert!(
                    s.is_finite() && s >= 0.0,
                    "expected CGEventSourceSecondsSinceLastEventType query to return non-negative finite seconds, got {s}"
                );
            }
            let disp_asleep = native::display_asleep_iokit();
            assert!(
                disp_asleep.is_some(),
                "expected AppleCLCD2 / IODisplayWrangler display power query to return Some(bool)"
            );
            if let Some(temp_c) = native::temperature_c_iokit() {
                assert!(
                    (15.0..=115.0).contains(&temp_c),
                    "expected live Mac temperature in 15.0..=115.0°C, got {temp_c}"
                );
            }
        }

        let pm = " displaysleep 0\n lowpowermode 1\n";
        assert_eq!(parse_low_power_mode(pm), "1");
    }
}
