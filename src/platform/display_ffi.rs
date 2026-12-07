use std::ffi::CString;
#[cfg(any(all(target_os = "macos", not(test)), test))]
use std::process::{Command, Stdio};
#[cfg(any(test, feature = "test-mocks"))]
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockScreenOutcome {
    pub method: &'static str,
    pub verified: bool,
}

pub trait DisplayBackend: Send + Sync {
    /// Returns `(builtin_display_ids, external_display_ids)`.
    fn get_displays(&self) -> (Vec<u32>, Vec<u32>);
    fn is_asleep(&self, display_id: u32) -> Option<bool>;
    fn get_brightness(&self, display_id: u32) -> Option<f32>;
    fn set_brightness(&self, display_id: u32, level: f32) -> bool;
    fn sleep_display_now(&self) -> bool;
    /// Put displays to sleep only while `should_continue()` remains true.
    /// Re-checks `should_continue()` immediately before triggering sleep and while waiting on
    /// any external fallback subprocess, aborting immediately if the condition flips.
    fn sleep_display_while(&self, should_continue: &mut dyn FnMut() -> bool) -> bool {
        if !should_continue() {
            return false;
        }
        self.sleep_display_now()
    }
    fn lock_screen_now(&self) -> Result<LockScreenOutcome, String>;
}

pub fn clamp_percent(value: f64) -> Result<u8, String> {
    if !value.is_finite() {
        return Err("percent must be a finite number between 0 and 100".to_string());
    }
    Ok(value.round().clamp(0.0, 100.0) as u8)
}

pub fn level_to_percent(level: f32) -> Option<u8> {
    if !level.is_finite() {
        return None;
    }
    Some((level.clamp(0.0, 1.0) * 100.0).round() as u8)
}

pub fn level_f64_to_percent(level: f64) -> Option<u8> {
    if !level.is_finite() {
        return None;
    }
    Some((level.clamp(0.0, 1.0) * 100.0).round() as u8)
}

#[cfg(any(test, feature = "test-mocks"))]
#[derive(Clone, Debug)]
struct MockDisplayState {
    mode: String,
    level: f32,
    asleep: bool,
    locked: bool,
}

#[cfg(any(test, feature = "test-mocks"))]
fn mock_display_mode() -> Option<String> {
    if let Ok(m) = std::env::var("MAC_CLAMSHELL_MOCK_DISPLAY") {
        let t = m.trim();
        if !t.is_empty() {
            return Some(t.to_ascii_lowercase());
        }
    }
    let has_mock_bright = std::env::var("MAC_CLAMSHELL_MOCK_BRIGHTNESS")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .is_some();
    let has_mock_lid = std::env::var("MAC_CLAMSHELL_MOCK_LID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .is_some();
    if has_mock_bright || has_mock_lid {
        return Some("builtin".to_string());
    }
    None
}

#[cfg(any(test, feature = "test-mocks"))]
fn mock_state_cell() -> &'static Mutex<Option<MockDisplayState>> {
    static MOCK: OnceLock<Mutex<Option<MockDisplayState>>> = OnceLock::new();
    MOCK.get_or_init(|| Mutex::new(None))
}

#[cfg(any(test, feature = "test-mocks"))]
fn with_mock_display<R>(f: impl FnOnce(&mut MockDisplayState) -> R) -> Option<R> {
    let mode = mock_display_mode()?;
    let mut guard = mock_state_cell().lock().unwrap_or_else(|e| e.into_inner());
    let needs_init = match guard.as_ref() {
        Some(st) => st.mode != mode,
        None => true,
    };
    if needs_init {
        let init_pct = std::env::var("MAC_CLAMSHELL_MOCK_BRIGHTNESS")
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .and_then(|v| clamp_percent(v).ok())
            .unwrap_or(60);
        let init_closed = std::env::var("MAC_CLAMSHELL_MOCK_LID")
            .ok()
            .map(|s| s.trim() == "closed")
            .unwrap_or(false);
        *guard = Some(MockDisplayState {
            mode,
            level: if init_closed {
                0.0
            } else {
                (init_pct as f32) / 100.0
            },
            asleep: init_closed,
            locked: false,
        });
    }
    guard.as_mut().map(f)
}

#[cfg(target_os = "macos")]
mod darwin {
    use super::*;
    use std::ffi::c_void;

    type CgGetOnlineDisplayListFn =
        unsafe extern "C" fn(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    // CoreGraphics `boolean_t` is 32-bit unsigned int on macOS, not 1-byte C99 `_Bool`.
    type CgDisplayIsBuiltinFn = unsafe extern "C" fn(display: u32) -> u32;
    type CgDisplayIsAsleepFn = unsafe extern "C" fn(display: u32) -> u32;
    type CgEventSourceSecondsSinceLastEventTypeFn =
        unsafe extern "C" fn(source_state_id: i32, event_type: u32) -> f64;

    type DsGetBrightnessFn = unsafe extern "C" fn(display: u32, brightness: *mut f32) -> i32;
    #[cfg(not(test))]
    type DsSetBrightnessFn = unsafe extern "C" fn(display: u32, brightness: f32) -> i32;
    #[cfg(not(test))]
    type SacLockScreenImmediateFn = unsafe extern "C" fn();

    #[cfg(not(test))]
    type IoServiceMatchingFn = unsafe extern "C" fn(name: *const libc::c_char) -> *mut c_void;
    #[cfg(not(test))]
    type IoServiceGetMatchingServiceFn =
        unsafe extern "C" fn(main_port: u32, matching: *mut c_void) -> u32;
    #[cfg(not(test))]
    type IoRegistryEntryCreateCfPropertyFn = unsafe extern "C" fn(
        entry: u32,
        key: *const c_void,
        allocator: *const c_void,
        options: u32,
    ) -> *const c_void;
    #[cfg(not(test))]
    type IoRegistryEntrySetCfPropertyFn =
        unsafe extern "C" fn(entry: u32, key: *const c_void, property: *const c_void) -> i32;
    #[cfg(not(test))]
    type IoObjectReleaseFn = unsafe extern "C" fn(object: u32) -> i32;
    #[cfg(not(test))]
    type CfStringCreateWithCStringFn = unsafe extern "C" fn(
        alloc: *const c_void,
        c_str: *const libc::c_char,
        encoding: u32,
    ) -> *const c_void;
    #[cfg(not(test))]
    type CfGetTypeIdFn = unsafe extern "C" fn(cf: *const c_void) -> usize;
    #[cfg(not(test))]
    type CfTypeIdFn = unsafe extern "C" fn() -> usize;
    #[cfg(not(test))]
    type CfReleaseFn = unsafe extern "C" fn(cf: *const c_void);

    struct CgApi {
        get_online: CgGetOnlineDisplayListFn,
        is_builtin: CgDisplayIsBuiltinFn,
        is_asleep: CgDisplayIsAsleepFn,
        seconds_since_last_event: Option<CgEventSourceSecondsSinceLastEventTypeFn>,
    }

    struct DsApi {
        get_brightness: DsGetBrightnessFn,
        #[cfg(not(test))]
        set_brightness: DsSetBrightnessFn,
    }

    #[cfg(not(test))]
    struct IoDisplaySleepApi {
        service_matching: IoServiceMatchingFn,
        get_matching_service: IoServiceGetMatchingServiceFn,
        create_cf_property: IoRegistryEntryCreateCfPropertyFn,
        set_cf_property: IoRegistryEntrySetCfPropertyFn,
        object_release: IoObjectReleaseFn,
        cf_get_type_id: CfGetTypeIdFn,
        cf_dict_type_id: CfTypeIdFn,
        cf_release: CfReleaseFn,
        io_pm_key: *const c_void,
        request_idle_key: *const c_void,
        cf_true: *const c_void,
    }

    #[cfg(not(test))]
    // Immutable CFStringRef/CFBooleanRef + system framework function pointers are safe to share.
    unsafe impl Send for IoDisplaySleepApi {}
    #[cfg(not(test))]
    unsafe impl Sync for IoDisplaySleepApi {}

    #[cfg(not(test))]
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGSessionCopyCurrentDictionary() -> *const c_void;
    }

    #[cfg(not(test))]
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(
            allocator: *const c_void,
            value: *const libc::c_char,
            encoding: u32,
        ) -> *const c_void;
        fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFGetTypeID(value: *const c_void) -> usize;
        fn CFBooleanGetTypeID() -> usize;
        fn CFBooleanGetValue(value: *const c_void) -> u8;
        fn CFNumberGetTypeID() -> usize;
        fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> u8;
        fn CFRelease(value: *const c_void);
    }

    #[cfg(not(test))]
    pub fn session_is_locked() -> Option<bool> {
        // The dictionary and key are owned references. The value is borrowed from the dictionary.
        unsafe {
            let dict = CGSessionCopyCurrentDictionary();
            if dict.is_null() {
                return None;
            }
            let key = CFStringCreateWithCString(
                std::ptr::null(),
                c"CGSSessionScreenIsLocked".as_ptr(),
                0x0800_0100, // kCFStringEncodingUTF8
            );
            let locked = if key.is_null() {
                None
            } else {
                let val = CFDictionaryGetValue(dict, key);
                CFRelease(key);
                (!val.is_null() && CFGetTypeID(val) == CFBooleanGetTypeID())
                    .then(|| CFBooleanGetValue(val) != 0)
            };
            CFRelease(dict);
            locked
        }
    }

    #[cfg(not(test))]
    pub fn session_locked_since_ts() -> Option<f64> {
        const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;
        unsafe {
            let dict = CGSessionCopyCurrentDictionary();
            if dict.is_null() {
                return None;
            }
            let key = CFStringCreateWithCString(
                std::ptr::null(),
                c"CGSSessionScreenLockedTime".as_ptr(),
                0x0800_0100, // kCFStringEncodingUTF8
            );
            let ts = if key.is_null() {
                None
            } else {
                let val = CFDictionaryGetValue(dict, key);
                CFRelease(key);
                if !val.is_null() && CFGetTypeID(val) == CFNumberGetTypeID() {
                    let mut out: f64 = 0.0;
                    let ok = CFNumberGetValue(val, K_CF_NUMBER_FLOAT64_TYPE, (&raw mut out).cast());
                    (ok != 0 && out.is_finite() && out > 0.0).then_some(out)
                } else {
                    None
                }
            };
            CFRelease(dict);
            ts
        }
    }

    unsafe fn load_sym(handle: *mut c_void, name: &str) -> Option<*mut c_void> {
        let c = CString::new(name).ok()?;
        let ptr = libc::dlsym(handle, c.as_ptr());
        if ptr.is_null() {
            None
        } else {
            Some(ptr)
        }
    }

    fn cg_api() -> Option<&'static CgApi> {
        static CG: OnceLock<Option<CgApi>> = OnceLock::new();
        CG.get_or_init(|| unsafe {
            let path =
                CString::new("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
                    .ok()?;
            let handle = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if handle.is_null() {
                return None;
            }
            let get_online = std::mem::transmute::<*mut c_void, CgGetOnlineDisplayListFn>(
                load_sym(handle, "CGGetOnlineDisplayList")?,
            );
            let is_builtin = std::mem::transmute::<*mut c_void, CgDisplayIsBuiltinFn>(load_sym(
                handle,
                "CGDisplayIsBuiltin",
            )?);
            let is_asleep = std::mem::transmute::<*mut c_void, CgDisplayIsAsleepFn>(load_sym(
                handle,
                "CGDisplayIsAsleep",
            )?);
            let seconds_since_last_event =
                load_sym(handle, "CGEventSourceSecondsSinceLastEventType").map(|ptr| {
                    std::mem::transmute::<*mut c_void, CgEventSourceSecondsSinceLastEventTypeFn>(
                        ptr,
                    )
                });
            Some(CgApi {
                get_online,
                is_builtin,
                is_asleep,
                seconds_since_last_event,
            })
        })
        .as_ref()
    }

    fn ds_api() -> Option<&'static DsApi> {
        static DS: OnceLock<Option<DsApi>> = OnceLock::new();
        DS.get_or_init(|| unsafe {
            let path = CString::new(
                "/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices",
            )
            .ok()?;
            let handle = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if handle.is_null() {
                return None;
            }
            let get_brightness = std::mem::transmute::<*mut c_void, DsGetBrightnessFn>(load_sym(
                handle,
                "DisplayServicesGetBrightness",
            )?);
            #[cfg(not(test))]
            let set_brightness = std::mem::transmute::<*mut c_void, DsSetBrightnessFn>(load_sym(
                handle,
                "DisplayServicesSetBrightness",
            )?);
            Some(DsApi {
                get_brightness,
                #[cfg(not(test))]
                set_brightness,
            })
        })
        .as_ref()
    }

    pub fn get_displays() -> (Vec<u32>, Vec<u32>) {
        let Some(api) = cg_api() else {
            return (Vec::new(), Vec::new());
        };
        let mut buf = [0u32; 16];
        let mut count = 0u32;
        let rc = unsafe { (api.get_online)(buf.len() as u32, buf.as_mut_ptr(), &mut count) };
        if rc != 0 {
            return (Vec::new(), Vec::new());
        }
        let n = (count as usize).min(buf.len());
        let mut builtins = Vec::new();
        let mut externals = Vec::new();
        for &did in &buf[..n] {
            if unsafe { (api.is_builtin)(did) != 0 } {
                builtins.push(did);
            } else {
                externals.push(did);
            }
        }
        (builtins, externals)
    }

    pub fn is_asleep(display_id: u32) -> Option<bool> {
        let api = cg_api()?;
        Some(unsafe { (api.is_asleep)(display_id) != 0 })
    }

    pub fn get_brightness(display_id: u32) -> Option<f32> {
        let api = ds_api()?;
        let mut val = 0.0f32;
        let rc = unsafe { (api.get_brightness)(display_id, &mut val) };
        if rc == 0 && val.is_finite() {
            Some(val)
        } else {
            None
        }
    }

    #[cfg(not(test))]
    fn sac_lock_fn() -> Option<SacLockScreenImmediateFn> {
        static SAC: OnceLock<Option<SacLockScreenImmediateFn>> = OnceLock::new();
        *SAC.get_or_init(|| unsafe {
            let path = CString::new(
                "/System/Library/PrivateFrameworks/login.framework/Versions/Current/login",
            )
            .ok()?;
            let handle = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if handle.is_null() {
                return None;
            }
            let sym = load_sym(handle, "SACLockScreenImmediate")?;
            Some(std::mem::transmute::<*mut c_void, SacLockScreenImmediateFn>(sym))
        })
    }

    #[cfg(not(test))]
    pub fn set_brightness(display_id: u32, level: f32) -> bool {
        let Some(api) = ds_api() else {
            return false;
        };
        let clamped = level.clamp(0.0, 1.0);
        unsafe { (api.set_brightness)(display_id, clamped) == 0 }
    }

    pub fn hid_idle_secs_cg() -> Option<f64> {
        const K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE: i32 = 1;
        const K_CG_ANY_INPUT_EVENT_TYPE: u32 = u32::MAX;
        let f = cg_api()?.seconds_since_last_event?;
        let secs = unsafe {
            f(
                K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE,
                K_CG_ANY_INPUT_EVENT_TYPE,
            )
        };
        (secs.is_finite() && secs >= 0.0).then_some(secs)
    }

    #[cfg(not(test))]
    fn io_display_sleep_api() -> Option<&'static IoDisplaySleepApi> {
        const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
        static API: OnceLock<Option<IoDisplaySleepApi>> = OnceLock::new();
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
            let service_matching = std::mem::transmute::<*mut c_void, IoServiceMatchingFn>(
                load_sym(iokit, "IOServiceMatching")?,
            );
            let get_matching_service =
                std::mem::transmute::<*mut c_void, IoServiceGetMatchingServiceFn>(load_sym(
                    iokit,
                    "IOServiceGetMatchingService",
                )?);
            let create_cf_property =
                std::mem::transmute::<*mut c_void, IoRegistryEntryCreateCfPropertyFn>(load_sym(
                    iokit,
                    "IORegistryEntryCreateCFProperty",
                )?);
            let set_cf_property =
                std::mem::transmute::<*mut c_void, IoRegistryEntrySetCfPropertyFn>(load_sym(
                    iokit,
                    "IORegistryEntrySetCFProperty",
                )?);
            let object_release = std::mem::transmute::<*mut c_void, IoObjectReleaseFn>(load_sym(
                iokit,
                "IOObjectRelease",
            )?);
            let cf_str_create = std::mem::transmute::<*mut c_void, CfStringCreateWithCStringFn>(
                load_sym(cf, "CFStringCreateWithCString")?,
            );
            let cf_get_type_id = std::mem::transmute::<*mut c_void, CfGetTypeIdFn>(load_sym(
                cf,
                "CFGetTypeID",
            )?);
            let cf_dict_type_id = std::mem::transmute::<*mut c_void, CfTypeIdFn>(load_sym(
                cf,
                "CFDictionaryGetTypeID",
            )?);
            let cf_release =
                std::mem::transmute::<*mut c_void, CfReleaseFn>(load_sym(cf, "CFRelease")?);
            let cf_true_sym = load_sym(cf, "kCFBooleanTrue")?;
            let cf_true = *(cf_true_sym as *const *const c_void);
            if cf_true.is_null() {
                return None;
            }
            let io_pm_key = cf_str_create(
                std::ptr::null(),
                c"IOPowerManagement".as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            if io_pm_key.is_null() {
                return None;
            }
            let request_idle_key = cf_str_create(
                std::ptr::null(),
                c"IORequestIdle".as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            if request_idle_key.is_null() {
                cf_release(io_pm_key);
                return None;
            }
            Some(IoDisplaySleepApi {
                service_matching,
                get_matching_service,
                create_cf_property,
                set_cf_property,
                object_release,
                cf_get_type_id,
                cf_dict_type_id,
                cf_release,
                io_pm_key,
                request_idle_key,
                cf_true,
            })
        })
        .as_ref()
    }

    #[cfg(not(test))]
    pub fn try_sleep_display_iokit(should_continue: &mut dyn FnMut() -> bool) -> bool {
        let Some(api) = io_display_sleep_api() else {
            return false;
        };
        unsafe {
            let matching = (api.service_matching)(c"IODisplayWrangler".as_ptr());
            if matching.is_null() {
                return false;
            }
            let wrangler = (api.get_matching_service)(0, matching);
            if wrangler == 0 {
                return false;
            }
            // Only use in-process `IODisplayWrangler` `IORequestIdle` when the wrangler exposes
            // `IOPowerManagement` (Intel Macs). On Apple Silicon, `IODisplayWrangler` is a stub
            // without `IOPowerManagement` and display sleep goes through SkyLight via `pmset`.
            let pm = (api.create_cf_property)(wrangler, api.io_pm_key, std::ptr::null(), 0);
            let has_pm_dict = !pm.is_null() && (api.cf_get_type_id)(pm) == (api.cf_dict_type_id)();
            if !pm.is_null() {
                (api.cf_release)(pm);
            }
            if !has_pm_dict || !should_continue() {
                let _ = (api.object_release)(wrangler);
                return false;
            }
            let kr = (api.set_cf_property)(wrangler, api.request_idle_key, api.cf_true);
            let _ = (api.object_release)(wrangler);
            kr == 0
        }
    }

    #[cfg(not(test))]
    pub fn lock_screen_immediate() -> bool {
        let Some(lock_fn) = sac_lock_fn() else {
            return false;
        };
        unsafe {
            lock_fn();
        }
        true
    }
}

#[cfg(any(test, feature = "test-mocks"))]
fn mock_lock_screen_for_state(st: &mut MockDisplayState) -> Result<LockScreenOutcome, String> {
    match st.mode.as_str() {
        "fail_lock" => Err("mock lock screen failed".to_string()),
        "pmset_locked" | "pmset_unconfirmed" => {
            st.asleep = true;
            st.locked = st.mode == "pmset_locked";
            confirm_lock_outcome("pmset", true, || Some(st.locked), Duration::ZERO)
        }
        "sac_locked" | "sac_submitted" => {
            st.locked = st.mode == "sac_locked";
            confirm_lock_outcome(
                "SACLockScreenImmediate",
                false,
                || Some(st.locked),
                Duration::ZERO,
            )
        }
        "cgsession_submitted" => {
            st.locked = false;
            confirm_lock_outcome("CGSession", false, || None, Duration::ZERO)
        }
        _ => {
            st.locked = true;
            Ok(LockScreenOutcome {
                method: "mock",
                verified: true,
            })
        }
    }
}

fn wait_for_session_lock(
    mut session_is_locked: impl FnMut() -> Option<bool>,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if session_is_locked() == Some(true) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(40)));
    }
}

fn confirm_lock_outcome(
    method: &'static str,
    require_verified: bool,
    session_is_locked: impl FnMut() -> Option<bool>,
    timeout: Duration,
) -> Result<LockScreenOutcome, String> {
    let verified = wait_for_session_lock(session_is_locked, timeout);
    if verified || !require_verified {
        Ok(LockScreenOutcome { method, verified })
    } else {
        Err("pmset put the display to sleep without a verified macOS session lock; a password-after-sleep delay may be configured".to_string())
    }
}

#[cfg(any(all(target_os = "macos", not(test)), test))]
fn run_cmd_status_while(
    cmd: &str,
    args: &[&str],
    timeout_ms: u64,
    should_continue: &mut dyn FnMut() -> bool,
) -> bool {
    if !should_continue() {
        return false;
    }
    let Ok(mut child) = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if !should_continue() || Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(all(target_os = "macos", not(test)))]
fn run_cmd_status(cmd: &str, args: &[&str], timeout_ms: u64) -> bool {
    run_cmd_status_while(cmd, args, timeout_ms, &mut || true)
}

#[cfg(all(target_os = "macos", not(test)))]
pub fn session_is_locked_fast() -> Option<bool> {
    darwin::session_is_locked()
}

#[cfg(any(not(target_os = "macos"), test))]
pub fn session_is_locked_fast() -> Option<bool> {
    None
}

#[cfg(all(target_os = "macos", not(test)))]
pub fn session_locked_since_ts_fast() -> Option<f64> {
    darwin::session_locked_since_ts()
}

#[cfg(any(not(target_os = "macos"), test))]
pub fn session_locked_since_ts_fast() -> Option<f64> {
    None
}

#[cfg(target_os = "macos")]
pub fn hid_idle_secs_cg_fast() -> Option<f64> {
    darwin::hid_idle_secs_cg()
}

#[cfg(not(target_os = "macos"))]
pub fn hid_idle_secs_cg_fast() -> Option<f64> {
    None
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MacOsDisplayBackend;

impl DisplayBackend for MacOsDisplayBackend {
    fn get_displays(&self) -> (Vec<u32>, Vec<u32>) {
        #[cfg(any(test, feature = "test-mocks"))]
        if let Some(res) = with_mock_display(|st| match st.mode.as_str() {
            "none" | "desktop" | "docked" => (Vec::new(), vec![2]),
            _ => (vec![1], Vec::new()),
        }) {
            return res;
        }
        #[cfg(target_os = "macos")]
        {
            darwin::get_displays()
        }
        #[cfg(not(target_os = "macos"))]
        {
            (Vec::new(), Vec::new())
        }
    }

    fn is_asleep(&self, display_id: u32) -> Option<bool> {
        #[cfg(any(test, feature = "test-mocks"))]
        if let Some(res) = with_mock_display(|st| match st.mode.as_str() {
            "none" | "desktop" | "docked" | "unknown_sleep" => None,
            "asleep" => Some(true),
            _ => Some(st.asleep),
        }) {
            return res;
        }
        #[cfg(target_os = "macos")]
        {
            darwin::is_asleep(display_id)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = display_id;
            None
        }
    }

    fn get_brightness(&self, display_id: u32) -> Option<f32> {
        #[cfg(any(test, feature = "test-mocks"))]
        if let Some(res) = with_mock_display(|st| match st.mode.as_str() {
            "none" | "desktop" | "docked" => None,
            _ => Some(st.level),
        }) {
            return res;
        }
        #[cfg(target_os = "macos")]
        {
            darwin::get_brightness(display_id)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = display_id;
            None
        }
    }

    fn set_brightness(&self, display_id: u32, level: f32) -> bool {
        #[cfg(any(test, feature = "test-mocks"))]
        if let Some(res) = with_mock_display(|st| match st.mode.as_str() {
            "none" | "desktop" | "docked" | "fail_set" => false,
            _ => {
                st.level = level.clamp(0.0, 1.0);
                if st.level > 0.0 {
                    st.asleep = false;
                }
                true
            }
        }) {
            return res;
        }
        #[cfg(all(target_os = "macos", not(test)))]
        {
            darwin::set_brightness(display_id, level)
        }
        #[cfg(any(not(target_os = "macos"), test))]
        {
            let _ = (display_id, level);
            false
        }
    }

    fn sleep_display_now(&self) -> bool {
        self.sleep_display_while(&mut || true)
    }

    fn sleep_display_while(&self, should_continue: &mut dyn FnMut() -> bool) -> bool {
        if !should_continue() {
            return false;
        }
        #[cfg(any(test, feature = "test-mocks"))]
        if let Some(res) = with_mock_display(|st| {
            if st.mode == "fail_sleep" {
                return false;
            }
            st.asleep = true;
            true
        }) {
            return res;
        }
        #[cfg(all(target_os = "macos", not(test)))]
        {
            if darwin::try_sleep_display_iokit(should_continue) {
                return true;
            }
            if !should_continue() {
                return false;
            }
            run_cmd_status_while(
                "/usr/bin/pmset",
                &["displaysleepnow"],
                3000,
                should_continue,
            )
        }
        #[cfg(any(not(target_os = "macos"), test))]
        {
            false
        }
    }

    fn lock_screen_now(&self) -> Result<LockScreenOutcome, String> {
        #[cfg(any(test, feature = "test-mocks"))]
        if let Some(res) = with_mock_display(mock_lock_screen_for_state) {
            return res;
        }
        #[cfg(all(target_os = "macos", not(test)))]
        {
            const LOCK_VERIFY_TIMEOUT: Duration = Duration::from_millis(800);
            if darwin::lock_screen_immediate() {
                return confirm_lock_outcome(
                    "SACLockScreenImmediate",
                    false,
                    darwin::session_is_locked,
                    LOCK_VERIFY_TIMEOUT,
                );
            }
            if run_cmd_status(
                "/System/Library/CoreServices/Menu Extras/User.menu/Contents/Resources/CGSession",
                &["-suspend"],
                3000,
            ) {
                return confirm_lock_outcome(
                    "CGSession",
                    false,
                    darwin::session_is_locked,
                    LOCK_VERIFY_TIMEOUT,
                );
            }
            if run_cmd_status("/usr/bin/pmset", &["displaysleepnow"], 3000) {
                return confirm_lock_outcome(
                    "pmset",
                    true,
                    darwin::session_is_locked,
                    LOCK_VERIFY_TIMEOUT,
                );
            }
            Err("failed to lock screen via SACLockScreenImmediate, CGSession, or pmset".to_string())
        }
        #[cfg(test)]
        {
            Err("refusing live host lock_screen_now under #[cfg(test)]".to_string())
        }
        #[cfg(all(not(target_os = "macos"), not(test)))]
        {
            Err("lock screen is only supported on macOS".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_lock_confirmation_is_method_agnostic_and_distinguishes_verified_vs_submitted() {
        let mut states = [None, Some(false), Some(true)].into_iter();
        assert_eq!(
            confirm_lock_outcome(
                "pmset",
                true,
                || states.next().unwrap(),
                Duration::from_millis(200),
            ),
            Ok(LockScreenOutcome {
                method: "pmset",
                verified: true,
            })
        );
        for state in [None, Some(false)] {
            let err = confirm_lock_outcome("pmset", true, || state, Duration::ZERO).unwrap_err();
            assert!(err.contains("display to sleep without a verified macOS session lock"));
        }

        let mut sac_states = [Some(false), Some(true)].into_iter();
        assert_eq!(
            confirm_lock_outcome(
                "SACLockScreenImmediate",
                false,
                || sac_states.next().unwrap(),
                Duration::from_millis(200),
            ),
            Ok(LockScreenOutcome {
                method: "SACLockScreenImmediate",
                verified: true,
            })
        );
        assert_eq!(
            confirm_lock_outcome("SACLockScreenImmediate", false, || None, Duration::ZERO),
            Ok(LockScreenOutcome {
                method: "SACLockScreenImmediate",
                verified: false,
            })
        );
        assert_eq!(
            confirm_lock_outcome("CGSession", false, || Some(false), Duration::ZERO),
            Ok(LockScreenOutcome {
                method: "CGSession",
                verified: false,
            })
        );
    }

    #[test]
    fn clamp_percent_mock_state_and_cfg_test_host_side_effect_guard() {
        assert_eq!(clamp_percent(-10.0).unwrap(), 0);
        assert_eq!(clamp_percent(0.0).unwrap(), 0);
        assert_eq!(clamp_percent(49.6).unwrap(), 50);
        assert_eq!(clamp_percent(150.0).unwrap(), 100);
        assert!(clamp_percent(f64::NAN).is_err());
        assert!(clamp_percent(f64::INFINITY).is_err());

        // Test mock state machine directly without mutating process-global env vars.
        let mut st = MockDisplayState {
            mode: "builtin".into(),
            level: 0.6,
            asleep: false,
            locked: false,
        };
        assert_eq!(
            mock_lock_screen_for_state(&mut st).unwrap(),
            LockScreenOutcome {
                method: "mock",
                verified: true,
            }
        );
        assert!(st.locked);

        st.mode = "sac_submitted".into();
        assert_eq!(
            mock_lock_screen_for_state(&mut st).unwrap(),
            LockScreenOutcome {
                method: "SACLockScreenImmediate",
                verified: false,
            }
        );

        st.mode = "pmset_unconfirmed".into();
        let pmset_err = mock_lock_screen_for_state(&mut st).unwrap_err();
        assert!(pmset_err.contains("display to sleep without a verified macOS session lock"));

        st.mode = "fail_lock".into();
        let err = mock_lock_screen_for_state(&mut st).unwrap_err();
        assert!(err.contains("mock lock screen failed"));

        // Under #[cfg(test)], real host side-effect calls MUST be refused cleanly.
        let backend = MacOsDisplayBackend;
        assert!(!backend.set_brightness(1, 0.5));
        assert!(!backend.sleep_display_now());
        assert!(!backend.sleep_display_while(&mut || true));
        let lock_err = backend.lock_screen_now().unwrap_err();
        assert!(lock_err.contains("#[cfg(test)]"));
    }

    #[test]
    fn run_cmd_status_while_aborts_before_spawn_and_kills_inflight_child() {
        // 1. Predicate false before spawn -> never spawns and returns false immediately
        assert!(!run_cmd_status_while(
            "/usr/bin/true",
            &[],
            1000,
            &mut || { false }
        ));

        // 2. Predicate true -> normal quick command succeeds
        assert!(run_cmd_status_while(
            "/usr/bin/true",
            &[],
            1000,
            &mut || { true }
        ));

        // 3. Predicate flips false while subprocess is running -> kills child promptly
        let mut checks = 0u32;
        let t0 = Instant::now();
        let ok = run_cmd_status_while("/bin/sleep", &["5"], 5000, &mut || {
            checks += 1;
            checks <= 2
        });
        assert!(!ok);
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "abortable subprocess must terminate promptly when predicate flips false"
        );
    }
}
