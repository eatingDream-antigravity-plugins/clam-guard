use crate::platform::display_ffi::{
    clamp_percent, level_f64_to_percent, level_to_percent, DisplayBackend, MacOsDisplayBackend,
};
use crate::platform::macos::{MacOsProbeBackend, ProbeBackend};
use crate::state::{
    load_guard_state, now_epoch_secs, save_guard_state, try_read_settings, DaemonLock, FileLock,
    GuardState,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const MIN_SLEEP_DEBOUNCE_SECS: f64 = 15.0;
pub const LOCK_AUTO_SLEEP_DELAY_SECS: f64 = 15.0;
pub const LOCK_AUTO_SLEEP_IDLE_SECS: f64 = 15.0;
pub const LOCK_SLEEP_FOLLOWUP_WINDOW_SECS: f64 = 11.0;
pub const LOCK_ORIGIN_ADVANCE_EPSILON_SECS: f64 = 1.0;
pub const MAX_OPEN_RESTORE_FOLLOWUP_TICKS: usize = 12;
pub const MAX_LOCK_SLEEP_FOLLOWUP_TICKS: usize = 24;
pub const FALLBACK_REENFORCE_SECS: f64 = 300.0;
pub const MAX_RESTORE_ATTEMPTS: u32 = 12;
pub const POST_RESTORE_WATCH_SECS: f64 = 6.0;
pub const OPEN_SYNC_EPSILON: f64 = 0.015;
pub const FAST_POLL_INTERVAL_MS: u64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuardTickOutcome {
    pub paused: bool,
    pub changed: bool,
    pub fast_poll: bool,
    pub open_restoring: bool,
    pub lock_sleeping: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardSleepReason {
    ClosedLid,
    LockAutoSleep,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GuardTickPlan {
    pub next: GuardState,
    pub changed: bool,
    pub sleep_display: bool,
    pub sleep_reason: Option<GuardSleepReason>,
}

pub fn hid_idle_meets_lock_sleep_threshold(hid_idle_secs: Option<f64>) -> bool {
    hid_idle_secs.is_some_and(|secs| secs.is_finite() && secs >= LOCK_AUTO_SLEEP_IDLE_SECS)
}

pub fn in_post_restore_watch(state: &GuardState, now: f64) -> bool {
    state.machine.last_restore_ts > 0.0
        && (now - state.machine.last_restore_ts) >= 0.0
        && (now - state.machine.last_restore_ts) <= POST_RESTORE_WATCH_SECS
}

pub fn guard_wants_fast_poll(state: &GuardState, now: f64) -> bool {
    state.machine.last_lid == "closed"
        || state.machine.needs_restore
        || state.user_intent.user_target
        || state.machine.locked_awake_since_ts > 0.0
        || in_post_restore_watch(state, now)
}

pub fn guard_is_open_restoring(state: &GuardState, now: f64) -> bool {
    state.machine.last_lid == "open"
        && (state.machine.needs_restore
            || state.user_intent.user_target
            || in_post_restore_watch(state, now))
}

pub fn guard_is_lock_sleeping(state: &GuardState, now: f64) -> bool {
    state.machine.last_lid == "open"
        && state.machine.locked_awake_since_ts > 0.0
        && (now - state.machine.locked_awake_since_ts).max(0.0) + LOCK_SLEEP_FOLLOWUP_WINDOW_SECS
            >= LOCK_AUTO_SLEEP_DELAY_SECS
        && (now - state.machine.last_sleep_ts).max(0.0) + LOCK_SLEEP_FOLLOWUP_WINDOW_SECS
            >= MIN_SLEEP_DEBOUNCE_SECS
}

pub fn guard_is_lock_sleeping_with_idle(
    state: &GuardState,
    now: f64,
    hid_idle_secs: Option<f64>,
) -> bool {
    guard_is_lock_sleeping(state, now)
        && hid_idle_secs.is_some_and(|secs| {
            secs.is_finite()
                && secs >= 0.0
                && secs + LOCK_SLEEP_FOLLOWUP_WINDOW_SECS >= LOCK_AUTO_SLEEP_IDLE_SECS
        })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    pub available: bool,
    pub asleep: bool,
    pub lid_closed: bool,
    pub internal_offline: bool,
    pub confirmed_asleep: bool,
    pub percent: Option<u8>,
    pub saved_percent: Option<u8>,
    pub builtin_count: usize,
    pub external_count: usize,
    pub mode: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrightnessAction {
    pub requested_percent: u8,
    pub applied: bool,
    pub deferred: bool,
    pub mode: String,
    pub percent: Option<u8>,
    pub saved_percent: u8,
    pub asleep: bool,
}

pub fn read_display_info(
    display: &dyn DisplayBackend,
    lid_state: &str,
    guard_state: &GuardState,
) -> DisplayInfo {
    let closed = lid_state == "closed";
    let (builtins, externals) = display.get_displays();
    let internal_offline = builtins.is_empty();
    let (cur_pct, confirmed_asleep) = if let Some(&primary) = builtins.first() {
        let cur = display.get_brightness(primary).and_then(level_to_percent);
        let slp = builtins
            .iter()
            .all(|&id| display.is_asleep(id) == Some(true));
        (cur, slp)
    } else {
        (None, false)
    };

    #[cfg(any(test, feature = "test-mocks"))]
    let mut saved_percent = level_f64_to_percent(guard_state.user_intent.saved_brightness);
    #[cfg(not(any(test, feature = "test-mocks")))]
    let saved_percent = level_f64_to_percent(guard_state.user_intent.saved_brightness);
    #[cfg(any(test, feature = "test-mocks"))]
    if let Ok(mock) = std::env::var("MAC_CLAMSHELL_MOCK_BRIGHTNESS") {
        if let Ok(v) = mock.trim().parse::<f64>() {
            if let Ok(pct) = clamp_percent(v) {
                if !guard_state.user_intent.user_target
                    && !guard_state.machine.needs_restore
                    && guard_state.machine.last_lid == "open"
                    && (guard_state.user_intent.saved_brightness - 0.20).abs() < 1e-6
                {
                    saved_percent = Some(pct);
                }
            }
        }
    }

    // Distinguish lidClosed, internalOffline, and confirmedAsleep accurately:
    // - In docked clamshell (lid closed + external monitor), macOS WindowServer usually takes
    //   the internal panel offline (`internal_offline = true`, `confirmed_asleep = false`).
    // - If an internal panel remains online while closed, only report `confirmed_asleep: true`
    //   and `asleep: true` when CoreGraphics actually confirms every built-in display is asleep.
    let available = closed || (!internal_offline && (cur_pct.is_some() || confirmed_asleep));
    let asleep = confirmed_asleep;
    let percent = cur_pct;
    let mode = if !available {
        "unavailable"
    } else if closed {
        "saved_target"
    } else if confirmed_asleep {
        "asleep"
    } else {
        "live"
    }
    .to_string();

    DisplayInfo {
        available,
        asleep,
        lid_closed: closed,
        internal_offline,
        confirmed_asleep,
        percent,
        saved_percent,
        builtin_count: builtins.len(),
        external_count: externals.len(),
        mode,
    }
}

/// Apply user-requested brightness (0..100%) safely and update ONLY `GuardState::user_intent`.
/// Guard machine state (`GuardState::machine`) stays owned strictly by the Display Guard loop.
pub fn apply_user_brightness_with_thermal(
    percent: f64,
    closed: Option<bool>,
    thermal_pressure: &str,
    state: &GuardState,
    display: &dyn DisplayBackend,
) -> Result<(GuardState, bool, BrightnessAction), String> {
    let target_pct = clamp_percent(percent)?;
    let level_f64 = ((target_pct as f64) / 100.0 * 1000.0).round() / 1000.0;
    let level_f32 = level_f64 as f32;
    let (builtins, _externals) = display.get_displays();
    let mut next = state.clone();

    if builtins.is_empty() && closed != Some(true) {
        return Err("no built-in display detected on this Mac".to_string());
    }

    let sleep_states: Vec<_> = builtins.iter().map(|&id| display.is_asleep(id)).collect();
    if closed != Some(false) || sleep_states.iter().any(|&state| state != Some(false)) {
        next.user_intent.saved_brightness = level_f64;
        next.user_intent.user_target = true;
        next.user_intent.user_override_thermal = false;
        let changed = next != *state;
        return Ok((
            next,
            changed,
            BrightnessAction {
                requested_percent: target_pct,
                applied: false,
                deferred: true,
                mode: "saved_target".to_string(),
                percent: builtins
                    .first()
                    .and_then(|&id| display.get_brightness(id))
                    .and_then(level_to_percent),
                saved_percent: target_pct,
                asleep: !builtins.is_empty() && sleep_states.iter().all(|&s| s == Some(true)),
            },
        ));
    }

    // Lid is open and built-in display is awake -> apply immediately; surface real FFI errors.
    let applied = builtins
        .iter()
        .all(|&d| display.set_brightness(d, level_f32));
    if !applied {
        return Err("failed to set built-in display brightness via DisplayServices".to_string());
    }

    let actual_pct = builtins
        .first()
        .and_then(|&d| display.get_brightness(d))
        .and_then(level_to_percent);
    let reported_pct = match actual_pct {
        Some(a) if a.abs_diff(target_pct) <= 1 => Some(target_pct),
        Some(a) => Some(a),
        None => Some(target_pct),
    };

    let high_thermal = matches!(thermal_pressure, "serious" | "critical");
    next.user_intent.saved_brightness = level_f64;
    // Preserve explicit <5% target only if a wake-restore is still pending so DP4 won't bump it to 20%.
    next.user_intent.user_target = target_pct < 5 && state.machine.needs_restore;
    // Honor explicit open-lid user brightness override while thermal pressure is high (or cap active);
    // cleared automatically by the guard once thermal pressure cools down or lid closes.
    next.user_intent.user_override_thermal = high_thermal || state.machine.thermal_capped;
    let changed = next != *state;

    Ok((
        next,
        changed,
        BrightnessAction {
            requested_percent: target_pct,
            applied: true,
            deferred: false,
            mode: "applied".to_string(),
            percent: reported_pct,
            saved_percent: target_pct,
            asleep: false,
        },
    ))
}

#[cfg(test)]
pub fn apply_user_brightness(
    percent: f64,
    closed: Option<bool>,
    state: &GuardState,
    display: &dyn DisplayBackend,
) -> Result<(GuardState, bool, BrightnessAction), String> {
    apply_user_brightness_with_thermal(percent, closed, "nominal", state, display)
}

fn sanitize_observed_ts(ts: Option<f64>, now: f64) -> Option<f64> {
    ts.filter(|&v| v.is_finite() && v > 0.0 && v <= now + 2.0)
        .map(|v| v.min(now))
}

/// Resolve the authoritative start timestamp (`locked_awake_since_ts`) for an open-lid locked-and-awake
/// window using native lock and display-on timestamps when available:
/// - Eliminates 0..interval polling phase lag on fresh lock or display wake.
/// - Advances the timer if an unlock/relock or display sleep/wake occurred between ticks.
/// - Fails safe to `now` when kernel timestamps predate `last_sleep_ts` or lack display-on proof
///   for an old lock timestamp (e.g. notification wake on Intel Macs).
fn resolve_locked_awake_since_ts(
    existing_since: f64,
    now: f64,
    last_sleep_ts: f64,
    screen_locked_since_ts: Option<f64>,
    display_on_ts: Option<f64>,
) -> f64 {
    let existing_valid =
        existing_since.is_finite() && existing_since > 0.0 && existing_since <= now;
    let lock_ts = sanitize_observed_ts(screen_locked_since_ts, now);
    let disp_ts = sanitize_observed_ts(display_on_ts, now);

    let observed_origin = match (lock_ts, disp_ts) {
        (Some(lt), Some(dt)) => {
            let origin = lt.max(dt);
            (origin > last_sleep_ts).then_some(origin)
        }
        (Some(lt), None) => {
            if existing_valid {
                (lt > last_sleep_ts).then_some(lt)
            } else {
                // Without display-on proof (e.g. Intel), only backdate a fresh lock (< 15s old)
                // so a stale lock timestamp from before display sleep never triggers instant sleep.
                (lt > last_sleep_ts && (now - lt) < LOCK_AUTO_SLEEP_DELAY_SECS).then_some(lt)
            }
        }
        (None, Some(dt)) => {
            if existing_valid {
                (dt > last_sleep_ts).then_some(dt)
            } else {
                (dt > last_sleep_ts && (now - dt) < LOCK_AUTO_SLEEP_DELAY_SECS).then_some(dt)
            }
        }
        (None, None) => None,
    };

    if existing_valid {
        if let Some(origin) = observed_origin {
            if origin > existing_since + LOCK_ORIGIN_ADVANCE_EPSILON_SECS {
                return origin;
            }
        }
        existing_since
    } else {
        observed_origin.unwrap_or(now)
    }
}

/// Evaluate one deterministic Display Guard tick (closed-lid sleep, wake-restore, lock-screen
/// auto-sleep, and optional thermal cap) WITHOUT invoking blocking display sleep while holding
/// `FileLock`. Callers MUST drop `FileLock` before executing `plan.sleep_display`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn evaluate_guard_tick_plan(
    closed: Option<bool>,
    screen_locked: Option<bool>,
    hid_idle_secs: Option<f64>,
    lock_auto_sleep: bool,
    thermal_pressure: &str,
    thermal_cap_pct: u8,
    state: &GuardState,
    now: f64,
    display: &dyn DisplayBackend,
) -> GuardTickPlan {
    evaluate_guard_tick_plan_with_origins(
        closed,
        screen_locked,
        hid_idle_secs,
        None,
        None,
        lock_auto_sleep,
        thermal_pressure,
        thermal_cap_pct,
        state,
        now,
        display,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate_guard_tick_plan_with_origins(
    closed: Option<bool>,
    screen_locked: Option<bool>,
    hid_idle_secs: Option<f64>,
    screen_locked_since_ts: Option<f64>,
    display_on_ts: Option<f64>,
    lock_auto_sleep: bool,
    thermal_pressure: &str,
    thermal_cap_pct: u8,
    state: &GuardState,
    now: f64,
    display: &dyn DisplayBackend,
) -> GuardTickPlan {
    // Fail-safe: on transient ioreg failure/timeout or desktop Mac, never flip lid state or touch brightness.
    let Some(is_closed) = closed else {
        return GuardTickPlan {
            next: state.clone(),
            changed: false,
            sleep_display: false,
            sleep_reason: None,
        };
    };

    let mut next = state.clone();
    let prev_lid = next.machine.last_lid.clone();
    let needs_restore = next.machine.needs_restore;
    let high_thermal = matches!(thermal_pressure, "serious" | "critical");
    let thermal_cooled = matches!(thermal_pressure, "nominal" | "fair");
    let thermal_unknown = !high_thermal && !thermal_cooled;
    let want_thermal_cap = !is_closed && high_thermal && (1..=100).contains(&thermal_cap_pct);

    let (builtins, externals) = display.get_displays();

    if is_closed {
        let was_closed = prev_lid == "closed";
        let pre_cap_restore =
            if next.machine.thermal_capped && !next.user_intent.user_override_thermal {
                next.machine
                    .pre_thermal_brightness
                    .filter(|v| v.is_finite() && *v > 0.01)
            } else {
                None
            };
        next.machine.thermal_capped = false;
        next.machine.pre_thermal_brightness = None;
        next.machine.last_restore_ts = 0.0;
        next.machine.locked_awake_since_ts = 0.0;
        next.user_intent.user_override_thermal = false;

        if !was_closed && !next.user_intent.user_target {
            let visible_brightness = builtins
                .iter()
                .filter(|&&id| display.is_asleep(id) == Some(false))
                .filter_map(|&id| display.get_brightness(id))
                .find(|&level| level > 0.01)
                .map(|level| ((level as f64) * 1000.0).round() / 1000.0);
            if let Some(saved) = pre_cap_restore.or(visible_brightness) {
                next.user_intent.saved_brightness = saved;
            }
            // Retry restore once the display wakes after undocked clamshell close or a thermal cap,
            // even if macOS already dimmed/slept the internal panel before this tick ran.
            next.machine.needs_restore |= externals.is_empty() || pre_cap_restore.is_some();
        }

        let mut sleep_reason = None;
        if externals.is_empty() {
            let elapsed = (now - next.machine.last_sleep_ts).max(0.0);
            let any_awake = if !builtins.is_empty() {
                builtins.iter().any(|&d| display.is_asleep(d) != Some(true))
            } else {
                elapsed >= FALLBACK_REENFORCE_SECS
            };
            let should_sleep = !was_closed || (any_awake && elapsed >= MIN_SLEEP_DEBOUNCE_SECS);
            if should_sleep {
                sleep_reason = Some(GuardSleepReason::ClosedLid);
                next.machine.last_sleep_ts = now;
                next.machine.needs_restore = true;
            }
        }

        next.machine.last_lid = "closed".to_string();
        next.machine.restore_attempts = 0;
        let changed = next != *state;
        return GuardTickPlan {
            next,
            changed,
            sleep_display: sleep_reason.is_some(),
            sleep_reason,
        };
    }

    // Lid is OPEN: clear any stale thermal override ONLY once thermal pressure is confirmed cooled.
    if thermal_cooled && next.user_intent.user_override_thermal {
        next.user_intent.user_override_thermal = false;
        next.machine.thermal_capped = false;
        next.machine.pre_thermal_brightness = None;
    }

    // Stage 1: Lid just opened or a deferred restore / user target is pending.
    if prev_lid == "closed" || needs_restore || next.user_intent.user_target {
        next.machine.locked_awake_since_ts = 0.0;
        let user_target = next.user_intent.user_target;
        let saved = if next.user_intent.saved_brightness.is_finite() {
            next.user_intent.saved_brightness
        } else {
            0.20
        };
        let desired = if user_target {
            saved.clamp(0.0, 1.0)
        } else if saved > 0.01 {
            saved.clamp(0.05, 1.0)
        } else {
            0.20
        };
        let cap_f64 = (thermal_cap_pct as f64) / 100.0;
        let apply_cap =
            want_thermal_cap && !next.user_intent.user_override_thermal && desired > cap_f64;
        let target = if apply_cap {
            cap_f64 as f32
        } else {
            desired as f32
        };

        let mut waiting_for_awake = false;
        let mut wrote_any = false;
        let restored_ok = if !builtins.is_empty() {
            let mut all_ok = true;
            for &did in &builtins {
                if display.is_asleep(did) != Some(false) {
                    waiting_for_awake = true;
                    all_ok = false;
                    continue;
                }
                let cur = display.get_brightness(did);
                // When a restore is pending (`needs_restore`), or user set a closed/asleep target,
                // or thermal capping is active, require brightness to match `target` rather than
                // skipping on any `cur >= 0.02` (which left the screen dim after Auto-Brightness
                // or a single F2 tap woke it at 3-10%).
                let match_tol = (target * 0.4).clamp(0.005, 0.02);
                let already_ok = if needs_restore || user_target || apply_cap {
                    cur.map(|c| (c - target).abs() <= match_tol)
                        .unwrap_or(false)
                } else {
                    // If macOS woke the display to a visible
                    // level on its own, keep and sync that level instead of overriding it.
                    cur.map(|c| c >= 0.02).unwrap_or(false)
                };
                if already_ok {
                    if !needs_restore && !user_target && !apply_cap {
                        if let Some(c) = cur {
                            next.user_intent.saved_brightness =
                                ((c as f64) * 1000.0).round() / 1000.0;
                        }
                    }
                    continue;
                }
                if !display.set_brightness(did, target) {
                    all_ok = false;
                    continue;
                }
                wrote_any = true;
                // Read back to catch writes silently ignored during WindowServer's wake transition.
                // Scale tolerance with target so dropped writes to 0.0 are caught even at the 5% floor.
                let tol = (target * 0.4).clamp(0.005, 0.05);
                if let Some(after) = display.get_brightness(did) {
                    if (after - target).abs() > tol {
                        all_ok = false;
                    }
                }
            }
            all_ok
        } else {
            false
        };

        if restored_ok {
            if apply_cap {
                next.machine.pre_thermal_brightness = Some(desired);
                next.machine.thermal_capped = true;
            }
            next.machine.last_lid = "open".to_string();
            next.machine.needs_restore = false;
            next.machine.restore_attempts = 0;
            next.user_intent.user_target = false;
            if wrote_any && target >= 0.05 {
                next.machine.last_restore_ts = now;
            } else {
                next.machine.last_restore_ts = 0.0;
            }
        } else if waiting_for_awake {
            // Wait for a confirmed awake panel without exhausting write retries.
            next.machine.last_lid = "open".to_string();
            next.machine.needs_restore = true;
        } else {
            let attempts = next.machine.restore_attempts.saturating_add(1);
            if attempts >= MAX_RESTORE_ATTEMPTS {
                next.machine.last_lid = "open".to_string();
                next.machine.needs_restore = false;
                next.machine.restore_attempts = 0;
                next.user_intent.user_target = false;
            } else {
                next.machine.last_lid = "open".to_string();
                next.machine.needs_restore = true;
                next.machine.restore_attempts = attempts;
            }
        }
        let changed = next != *state;
        return GuardTickPlan {
            next,
            changed,
            sleep_display: false,
            sleep_reason: None,
        };
    }

    // Stage 2: Steady-state open lid — enforce or lift optional thermal brightness cap,
    // respecting explicit user thermal overrides.
    if want_thermal_cap && !next.user_intent.user_override_thermal {
        let cap_level = ((thermal_cap_pct as f32) / 100.0).clamp(0.01, 1.0);
        let clobber_watch =
            in_post_restore_watch(&next, now) && next.user_intent.saved_brightness >= 0.02;
        let saved_target = if next.user_intent.saved_brightness.is_finite()
            && next.user_intent.saved_brightness > 0.01
        {
            next.user_intent.saved_brightness.clamp(0.05, 1.0) as f32
        } else {
            0.20
        };
        for &did in &builtins {
            if display.is_asleep(did) != Some(false) {
                continue;
            }
            if let Some(cur) = display.get_brightness(did) {
                if cur > cap_level + 0.015 {
                    if !next.machine.thermal_capped {
                        next.machine.pre_thermal_brightness =
                            Some(((cur as f64) * 1000.0).round() / 1000.0);
                    }
                    if display.set_brightness(did, cap_level) {
                        next.machine.thermal_capped = true;
                        next.machine.last_restore_ts = 0.0;
                    }
                } else if clobber_watch && cur < 0.02 {
                    let _ = display.set_brightness(did, saved_target.min(cap_level));
                }
            }
        }
    } else if next.machine.thermal_capped {
        if next.user_intent.user_override_thermal {
            // User explicitly set brightness while hot: relinquish thermal cap state without
            // overwriting the user's brightness.
            next.machine.thermal_capped = false;
            next.machine.pre_thermal_brightness = None;
        } else if thermal_unknown && thermal_cap_pct > 0 {
            // Fail-safe: when thermal pressure probe is unknown/degraded, keep the active
            // thermal cap and pre-thermal restore target intact until cool-down is confirmed
            // or the user explicitly disables thermal_cap_pct.
        } else if !builtins.is_empty() {
            // Confirmed cooled down (or thermal cap disabled): only clear thermal_capped once an
            // online, awake built-in display actually receives the restored brightness.
            let restore_level = next
                .machine
                .pre_thermal_brightness
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(next.user_intent.saved_brightness)
                .clamp(0.05, 1.0) as f32;
            let mut restored_any = false;
            let mut all_ok = true;
            for &did in &builtins {
                if display.is_asleep(did) != Some(false) {
                    all_ok = false;
                    continue;
                }
                if display.set_brightness(did, restore_level) {
                    restored_any = true;
                } else {
                    all_ok = false;
                }
            }
            if all_ok && restored_any {
                next.machine.thermal_capped = false;
                next.machine.pre_thermal_brightness = None;
            }
        }
    } else if in_post_restore_watch(&next, now) && next.user_intent.saved_brightness >= 0.02 {
        // Post-wake clobber watch: macOS loginwindow / CoreBrightness can reset brightness back
        // to ~0% 1-3s after Display is turned on. Re-apply saved brightness if it drops to black
        // (<2%), while leaving any normal manual adjustment (>=2%) untouched.
        let saved = if next.user_intent.saved_brightness.is_finite()
            && next.user_intent.saved_brightness > 0.01
        {
            next.user_intent.saved_brightness.clamp(0.05, 1.0)
        } else {
            0.20
        };
        let target = saved as f32;
        for &did in &builtins {
            if display.is_asleep(did) != Some(false) {
                continue;
            }
            if let Some(cur) = display.get_brightness(did) {
                if cur < 0.02 {
                    let _ = display.set_brightness(did, target);
                }
            }
        }
    } else if let Some(&primary) = builtins.first() {
        // Keep `saved_brightness` fresh while open & awake so keyboard/Control Center adjustments
        // are preserved even if macOS fades or disconnects the panel before our closed-lid tick.
        if display.is_asleep(primary) == Some(false) {
            if let Some(cur) = display.get_brightness(primary) {
                if cur > 0.01 {
                    let rounded = ((cur as f64) * 1000.0).round() / 1000.0;
                    if (rounded - next.user_intent.saved_brightness).abs() >= OPEN_SYNC_EPSILON {
                        next.user_intent.saved_brightness = rounded;
                        next.user_intent.user_target = false;
                    }
                }
            }
        }
    }

    let any_awake = !builtins.is_empty()
        && builtins
            .iter()
            .any(|&d| display.is_asleep(d) == Some(false));
    let mut sleep_reason = None;
    if lock_auto_sleep && screen_locked == Some(true) && any_awake {
        let sleep_cutoff_ts = next
            .machine
            .last_sleep_ts
            .max(next.machine.last_locked_display_asleep_ts);
        next.machine.locked_awake_since_ts = resolve_locked_awake_since_ts(
            next.machine.locked_awake_since_ts,
            now,
            sleep_cutoff_ts,
            screen_locked_since_ts,
            display_on_ts,
        );
        if (now - next.machine.locked_awake_since_ts) >= LOCK_AUTO_SLEEP_DELAY_SECS
            && hid_idle_meets_lock_sleep_threshold(hid_idle_secs)
            && (now - next.machine.last_sleep_ts).max(0.0) >= MIN_SLEEP_DEBOUNCE_SECS
        {
            sleep_reason = Some(GuardSleepReason::LockAutoSleep);
            next.machine.last_sleep_ts = now;
        }
    } else {
        let had_locked_timer = next.machine.locked_awake_since_ts > 0.0;
        next.machine.locked_awake_since_ts = 0.0;
        if screen_locked == Some(true) && !any_awake && !builtins.is_empty() {
            // Record observed display sleep while locked (once per awake->asleep or relock
            // cycle to avoid steady-state disk writes) so Intel Macs without a display-on
            // timestamp do not backdate a subsequent notification wake to the older lock time.
            let lock_ts = sanitize_observed_ts(screen_locked_since_ts, now);
            let needs_sleep_mark = had_locked_timer
                || next.machine.last_locked_display_asleep_ts == 0.0
                || lock_ts.is_some_and(|lt| lt >= next.machine.last_locked_display_asleep_ts);
            if needs_sleep_mark {
                next.machine.last_locked_display_asleep_ts =
                    next.machine.last_locked_display_asleep_ts.max(now);
            }
        } else if screen_locked == Some(false) {
            next.machine.last_locked_display_asleep_ts = 0.0;
        }
    }

    next.machine.last_lid = "open".to_string();
    next.machine.needs_restore = false;
    next.machine.restore_attempts = 0;
    let changed = next != *state;
    GuardTickPlan {
        next,
        changed,
        sleep_display: sleep_reason.is_some(),
        sleep_reason,
    }
}

/// Execute one deterministic Display Guard tick (including sleep side effect) for direct callers/tests.
#[cfg(test)]
pub fn evaluate_guard_tick_with_thermal(
    closed: Option<bool>,
    thermal_pressure: &str,
    thermal_cap_pct: u8,
    state: &GuardState,
    now: f64,
    display: &dyn DisplayBackend,
) -> (GuardState, bool) {
    let plan = evaluate_guard_tick_plan(
        closed,
        None,
        None,
        true,
        thermal_pressure,
        thermal_cap_pct,
        state,
        now,
        display,
    );
    if plan.sleep_display {
        let _ = display.sleep_display_now();
    }
    (plan.next, plan.changed)
}

#[cfg(test)]
pub fn evaluate_guard_tick(
    closed: Option<bool>,
    state: &GuardState,
    now: f64,
    display: &dyn DisplayBackend,
) -> (GuardState, bool) {
    evaluate_guard_tick_with_thermal(closed, "nominal", 0, state, now, display)
}

pub fn set_brightness_synced(
    data_dir: &Path,
    percent: f64,
    lid_override: Option<bool>,
    probe: &dyn ProbeBackend,
    display: &dyn DisplayBackend,
) -> Result<BrightnessAction, String> {
    let _lock = FileLock::acquire(data_dir, true)
        .map_err(|e| format!("failed to acquire display-guard lock: {e}"))?;
    let state = load_guard_state(data_dir);
    let pressure = probe.thermal_pressure_fast();
    // Always probe real hardware lid state inside FileLock before any hardware brightness write.
    // `--lid-state closed` (Some(true)) may force a safe deferred write, but `--lid-state open`
    // (Some(false)) can NEVER bypass the real hardware lid check.
    let hw_closed = probe.lid_closed_fast();
    let closed = match lid_override {
        Some(true) => Some(true),
        Some(false) | None => hw_closed,
    };
    let (next, changed, action) =
        apply_user_brightness_with_thermal(percent, closed, &pressure, &state, display)?;
    if changed {
        save_guard_state(data_dir, &next)
            .map_err(|e| format!("failed to persist display-guard state: {e}"))?;
    }
    Ok(action)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockSleepAbortKind {
    UnlockedOrLidChanged,
    HidActive,
    DisplayAlreadyAsleep,
}

fn closed_lid_sleep_still_valid(probe: &dyn ProbeBackend, display: &dyn DisplayBackend) -> bool {
    probe.lid_closed_fast() == Some(true) && display.get_displays().1.is_empty()
}

fn check_lock_auto_sleep_invariants(
    probe: &dyn ProbeBackend,
    planned_locked_since: f64,
) -> Result<(), LockSleepAbortKind> {
    if probe.lid_closed_fast() != Some(false) || probe.screen_locked_fast() != Some(true) {
        return Err(LockSleepAbortKind::UnlockedOrLidChanged);
    }
    if planned_locked_since > 0.0 {
        let recheck_now = now_epoch_secs();
        if sanitize_observed_ts(probe.screen_locked_since_ts_fast(), recheck_now)
            .is_some_and(|ts| ts > planned_locked_since + LOCK_ORIGIN_ADVANCE_EPSILON_SECS)
            || sanitize_observed_ts(probe.builtin_display_on_ts_fast(), recheck_now)
                .is_some_and(|ts| ts > planned_locked_since + LOCK_ORIGIN_ADVANCE_EPSILON_SECS)
        {
            return Err(LockSleepAbortKind::UnlockedOrLidChanged);
        }
    }
    if !hid_idle_meets_lock_sleep_threshold(probe.hid_idle_secs_fast()) {
        return Err(LockSleepAbortKind::HidActive);
    }
    Ok(())
}

fn any_builtin_display_awake(display: &dyn DisplayBackend) -> bool {
    let (builtins, _externals) = display.get_displays();
    !builtins.is_empty()
        && builtins
            .iter()
            .any(|&d| display.is_asleep(d) == Some(false))
}

/// Run one lock-coordinated Display Guard tick if `settings.guard_enabled` is true.
/// Drops `FileLock` BEFORE executing display sleep so user brightness calls never stall,
/// and re-verifies lock + HID idle immediately before and during open-lid lock auto-sleep.
pub fn run_guard_tick_locked(
    data_dir: &Path,
    probe: &dyn ProbeBackend,
    display: &dyn DisplayBackend,
) -> Result<GuardTickOutcome, String> {
    let settings = match try_read_settings(data_dir) {
        Ok(s) if s.guard_enabled => s,
        _ => {
            return Ok(GuardTickOutcome {
                paused: true,
                changed: false,
                fast_poll: false,
                open_restoring: false,
                lock_sleeping: false,
            });
        }
    };
    let (mut plan, prev_machine, now, hid_idle_secs, mut persisted_changed, _sleep_lock) = {
        let Ok(Some(_lock)) = FileLock::acquire(data_dir, false) else {
            return Ok(GuardTickOutcome {
                paused: false,
                changed: false,
                fast_poll: false,
                open_restoring: false,
                lock_sleeping: false,
            });
        };
        let state = load_guard_state(data_dir);
        let prev_machine = state.machine.clone();
        let pressure = probe.thermal_pressure_fast();
        let closed = probe.lid_closed_fast();
        let screen_locked = probe.screen_locked_fast();
        let now = now_epoch_secs();
        let (hid_idle_secs, screen_locked_since_ts, display_on_ts) =
            if closed == Some(false) && settings.lock_auto_sleep && screen_locked == Some(true) {
                (
                    probe.hid_idle_secs_fast(),
                    probe.screen_locked_since_ts_fast(),
                    probe.builtin_display_on_ts_fast(),
                )
            } else {
                (None, None, None)
            };
        let mut plan = evaluate_guard_tick_plan_with_origins(
            closed,
            screen_locked,
            hid_idle_secs,
            screen_locked_since_ts,
            display_on_ts,
            settings.lock_auto_sleep,
            &pressure,
            settings.thermal_bright_cap_pct,
            &state,
            now,
            display,
        );
        let mut persisted_changed = false;
        let mut sleep_lock = None;
        match plan.sleep_reason {
            Some(GuardSleepReason::LockAutoSleep) => {
                // Serialize concurrent lock-sleep attempts via a dedicated non-blocking flock
                // without holding `display-guard.lock` (so user brightness calls never stall),
                // and defer advancing `last_sleep_ts` until the pre-sleep check passes.
                match FileLock::acquire_sleep_lock(data_dir, false) {
                    Ok(Some(lock)) => {
                        sleep_lock = Some(lock);
                        let mut pre_sleep = plan.next.clone();
                        pre_sleep.machine.last_sleep_ts = state.machine.last_sleep_ts;
                        if pre_sleep != state {
                            save_guard_state(data_dir, &pre_sleep).map_err(|e| {
                                format!("failed to persist display-guard state: {e}")
                            })?;
                            persisted_changed = true;
                        }
                    }
                    _ => {
                        plan.sleep_reason = None;
                        plan.sleep_display = false;
                        plan.next = state;
                    }
                }
            }
            _ => {
                if plan.changed {
                    save_guard_state(data_dir, &plan.next)
                        .map_err(|e| format!("failed to persist display-guard state: {e}"))?;
                    persisted_changed = true;
                }
            }
        }
        (
            plan,
            prev_machine,
            now,
            hid_idle_secs,
            persisted_changed,
            sleep_lock,
        )
    };

    let mut final_hid_idle = hid_idle_secs;
    match plan.sleep_reason {
        Some(GuardSleepReason::ClosedLid) => {
            let mut closed_aborted = false;
            let mut should_continue = || {
                let ok = closed_lid_sleep_still_valid(probe, display);
                if !ok {
                    closed_aborted = true;
                }
                ok
            };
            let _ = display.sleep_display_while(&mut should_continue);
            if closed_aborted {
                // Keep an unissued initial closed-lid sleep pending so the next confirmed-closed
                // tick retries immediately rather than waiting for the debounce/fallback timer.
                if let Ok(Some(_lock)) = FileLock::acquire(data_dir, true) {
                    let mut fresh = load_guard_state(data_dir);
                    fresh.machine.last_sleep_ts = prev_machine.last_sleep_ts;
                    if prev_machine.last_lid != "closed" {
                        fresh.machine.last_lid = prev_machine.last_lid;
                    }
                    save_guard_state(data_dir, &fresh)
                        .map_err(|e| format!("failed to persist display-guard state: {e}"))?;
                    plan.next = fresh;
                }
            }
        }
        Some(GuardSleepReason::LockAutoSleep) => {
            // Final TOCTOU barrier immediately before display sleep (and polled while any
            // external `pmset` fallback runs): abort immediately if the user unlocked, produced
            // HID input, closed the lid, or the display was already asleep before submission.
            let planned_locked_since = plan.next.machine.locked_awake_since_ts;
            let mut abort_kind: Option<LockSleepAbortKind> = None;
            if let Err(kind) = check_lock_auto_sleep_invariants(probe, planned_locked_since) {
                abort_kind = Some(kind);
            } else if !any_builtin_display_awake(display) {
                abort_kind = Some(LockSleepAbortKind::DisplayAlreadyAsleep);
            }
            let slept = if abort_kind.is_none() {
                // Once sleep is initiated, check only lid/lock/HID invariants (not `is_asleep`)
                // so display sleep caused by our own request completes cleanly instead of aborting.
                let mut should_continue =
                    || match check_lock_auto_sleep_invariants(probe, planned_locked_since) {
                        Ok(()) => true,
                        Err(kind) => {
                            abort_kind = Some(kind);
                            false
                        }
                    };
                display.sleep_display_while(&mut should_continue)
            } else {
                false
            };
            if abort_kind.is_none() {
                if let Ok(Some(_lock)) = FileLock::acquire(data_dir, true) {
                    let mut fresh = load_guard_state(data_dir);
                    fresh.machine.last_sleep_ts = fresh.machine.last_sleep_ts.max(now);
                    if slept {
                        fresh.machine.locked_awake_since_ts = 0.0;
                    }
                    save_guard_state(data_dir, &fresh)
                        .map_err(|e| format!("failed to persist display-guard state: {e}"))?;
                    plan.next = fresh;
                    persisted_changed = true;
                }
            } else {
                // Only clear `locked_awake_since_ts` under `FileLock` if the reloaded timer still
                // belongs to this cancelled sleep plan; preserve any newer timer persisted by a
                // concurrent tick (e.g., after an unlock/relock or display wake).
                let should_clear_plan = matches!(
                    abort_kind,
                    Some(
                        LockSleepAbortKind::UnlockedOrLidChanged
                            | LockSleepAbortKind::DisplayAlreadyAsleep
                    )
                ) || probe.screen_locked_fast() != Some(true);
                if let Ok(Some(_lock)) = FileLock::acquire(data_dir, true) {
                    let mut fresh = load_guard_state(data_dir);
                    let timer_matches_cancelled_plan = fresh.machine.locked_awake_since_ts > 0.0
                        && (planned_locked_since <= 0.0
                            || fresh.machine.locked_awake_since_ts
                                <= planned_locked_since + LOCK_ORIGIN_ADVANCE_EPSILON_SECS);
                    if should_clear_plan && timer_matches_cancelled_plan {
                        fresh.machine.locked_awake_since_ts = 0.0;
                        save_guard_state(data_dir, &fresh)
                            .map_err(|e| format!("failed to persist display-guard state: {e}"))?;
                        persisted_changed = true;
                    }
                    plan.next = fresh;
                }
                final_hid_idle = if plan.next.machine.locked_awake_since_ts > 0.0 {
                    probe.hid_idle_secs_fast()
                } else {
                    None
                };
            }
        }
        None => {}
    }
    drop(_sleep_lock);

    Ok(GuardTickOutcome {
        paused: false,
        changed: persisted_changed,
        fast_poll: guard_wants_fast_poll(&plan.next, now),
        open_restoring: guard_is_open_restoring(&plan.next, now),
        lock_sleeping: guard_is_lock_sleeping_with_idle(&plan.next, now, final_hid_idle),
    })
}

pub fn run_watch_once(data_dir: &Path) -> Result<(), String> {
    let probe = MacOsProbeBackend::default();
    let display = MacOsDisplayBackend;
    let mut outcome = run_guard_tick_locked(data_dir, &probe, &display)?;
    // When invoked on lid open or imminent lock-screen auto-sleep (e.g. via LaunchAgent), follow
    // through display wake (<=6s) or 15s idle lock-sleep (<=12s, covering 10s default StartInterval)
    // within the same run instead of waiting another interval.
    let mut step = 0usize;
    loop {
        let should_continue = (outcome.open_restoring && step < MAX_OPEN_RESTORE_FOLLOWUP_TICKS)
            || (outcome.lock_sleeping && step < MAX_LOCK_SLEEP_FOLLOWUP_TICKS);
        if !should_continue {
            break;
        }
        std::thread::sleep(Duration::from_millis(FAST_POLL_INTERVAL_MS));
        step += 1;
        outcome = run_guard_tick_locked(data_dir, &probe, &display)?;
    }
    Ok(())
}

static STOP_DAEMON: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_sig: libc::c_int) {
    STOP_DAEMON.store(true, Ordering::Relaxed);
}

pub fn run_watch_daemon(data_dir: &Path, interval_secs: u64) -> Result<(), String> {
    let _daemon_lock = DaemonLock::try_acquire(data_dir)
        .map_err(|e| format!("failed to acquire display-guard daemon lock: {e}"))?
        .ok_or("another display-guard daemon already holds the lock")?;
    STOP_DAEMON.store(false, Ordering::Relaxed);
    unsafe {
        libc::signal(libc::SIGINT, handle_signal as *const () as usize);
        libc::signal(libc::SIGTERM, handle_signal as *const () as usize);
    }
    let probe = MacOsProbeBackend::default();
    let display = MacOsDisplayBackend;
    let normal_dur = Duration::from_secs(interval_secs.clamp(2, 300));
    let fast_dur = Duration::from_millis(FAST_POLL_INTERVAL_MS);
    while !STOP_DAEMON.load(Ordering::Relaxed) {
        let fast = run_guard_tick_locked(data_dir, &probe, &display)
            .map(|o| o.fast_poll)
            .unwrap_or(false);
        let sleep_dur = if fast { fast_dur } else { normal_dur };
        let steps = (sleep_dur.as_millis() / 250).max(1);
        for _ in 0..steps {
            if STOP_DAEMON.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::macos::{HardwareProbe, StaticHostInfo};
    use crate::state::DisplayGuardSummary;
    use std::sync::Mutex;

    struct MockDisplay {
        builtins: Mutex<Vec<u32>>,
        externals: Mutex<Vec<u32>>,
        asleep: Mutex<Option<bool>>,
        brightness: Mutex<Option<f32>>,
        fail_set: Mutex<bool>,
        drop_writes: Mutex<bool>,
        writes: Mutex<Vec<(u32, f32)>>,
        sleeps: Mutex<u32>,
        display_calls: Mutex<u32>,
    }

    impl MockDisplay {
        fn new(brightness: f32, asleep: bool) -> Self {
            Self {
                builtins: Mutex::new(vec![1]),
                externals: Mutex::new(vec![]),
                asleep: Mutex::new(Some(asleep)),
                brightness: Mutex::new(Some(brightness)),
                fail_set: Mutex::new(false),
                drop_writes: Mutex::new(false),
                writes: Mutex::new(vec![]),
                sleeps: Mutex::new(0),
                display_calls: Mutex::new(0),
            }
        }
    }

    impl DisplayBackend for MockDisplay {
        fn get_displays(&self) -> (Vec<u32>, Vec<u32>) {
            *self.display_calls.lock().unwrap() += 1;
            (
                self.builtins.lock().unwrap().clone(),
                self.externals.lock().unwrap().clone(),
            )
        }
        fn is_asleep(&self, _id: u32) -> Option<bool> {
            *self.asleep.lock().unwrap()
        }
        fn get_brightness(&self, _id: u32) -> Option<f32> {
            *self.brightness.lock().unwrap()
        }
        fn set_brightness(&self, id: u32, level: f32) -> bool {
            if *self.fail_set.lock().unwrap() {
                return false;
            }
            self.writes.lock().unwrap().push((id, level));
            if !*self.drop_writes.lock().unwrap() {
                *self.brightness.lock().unwrap() = Some(level);
            }
            true
        }
        fn sleep_display_now(&self) -> bool {
            *self.sleeps.lock().unwrap() += 1;
            *self.asleep.lock().unwrap() = Some(true);
            true
        }
        fn lock_screen_now(
            &self,
        ) -> Result<crate::platform::display_ffi::LockScreenOutcome, String> {
            Ok(crate::platform::display_ffi::LockScreenOutcome {
                method: "mock",
                verified: true,
            })
        }
    }

    struct LidProbe<F>(F);

    impl<F: Fn() -> Option<bool> + Send + Sync> ProbeBackend for LidProbe<F> {
        fn static_host(&self) -> StaticHostInfo {
            unreachable!("brightness does not probe the host")
        }
        fn probe_hardware(&self) -> HardwareProbe {
            unreachable!("brightness only needs the fast probes")
        }
        fn lid_closed_fast(&self) -> Option<bool> {
            (self.0)()
        }
    }

    #[test]
    fn brightness_checks_lid_after_waiting_for_guard_lock() {
        let dir =
            std::env::temp_dir().join(format!("clamshell-brightness-lock-{}", std::process::id()));
        let guard = FileLock::acquire(&dir, true).unwrap().unwrap();
        let closed = AtomicBool::new(false);
        let probe = LidProbe(|| {
            let observed = closed.load(Ordering::SeqCst);
            assert!(FileLock::acquire(&dir, false).unwrap().is_none());
            Some(observed)
        });
        let display = MockDisplay::new(0.7, false);
        std::thread::scope(|scope| {
            let (started, wait) = std::sync::mpsc::channel();
            let (dir, probe, display) = (&dir, &probe, &display);
            let writer = scope.spawn(move || {
                started.send(()).unwrap();
                set_brightness_synced(dir, 41.0, None, probe, display).unwrap()
            });
            wait.recv().unwrap();
            closed.store(true, Ordering::SeqCst);
            drop(guard);
            assert_eq!(writer.join().unwrap().mode, "saved_target");
        });
        assert!(display.writes.lock().unwrap().is_empty());
        assert_eq!(load_guard_state(&dir).user_intent.saved_brightness, 0.41);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn brightness_saves_intent_and_guard_waits_for_confirmed_awake_panel() {
        let dir =
            std::env::temp_dir().join(format!("clamshell-brightness-awake-{}", std::process::id()));
        let display = MockDisplay::new(0.7, false);
        for (closed, asleep) in [
            (None, Some(false)),
            (Some(false), None),
            (Some(false), Some(true)),
        ] {
            *display.asleep.lock().unwrap() = asleep;
            let action =
                set_brightness_synced(&dir, 37.0, None, &LidProbe(|| closed), &display).unwrap();
            assert_eq!(action.mode, "saved_target");
            assert!(action.deferred);
            assert!(!action.applied);
            let state = load_guard_state(&dir);
            assert_eq!(state.user_intent.saved_brightness, 0.37);
            assert!(state.user_intent.user_target);
            let outcome = run_guard_tick_locked(&dir, &LidProbe(|| closed), &display).unwrap();
            assert!(outcome.fast_poll);
            assert_eq!(load_guard_state(&dir).machine.restore_attempts, 0);
            assert!(display.writes.lock().unwrap().is_empty());
        }

        *display.asleep.lock().unwrap() = Some(false);
        run_guard_tick_locked(&dir, &LidProbe(|| Some(false)), &display).unwrap();
        assert_eq!(*display.writes.lock().unwrap(), [(1, 0.37)]);
        assert!(!load_guard_state(&dir).user_intent.user_target);

        // `--lid-state open` (Some(false)) still probes hardware and only applies when
        // hardware confirms open + display awake; `--lid-state closed` forces safe deferral.
        let action =
            set_brightness_synced(&dir, 50.0, Some(false), &LidProbe(|| Some(false)), &display)
                .unwrap();
        assert!(action.applied);
        let deferred =
            set_brightness_synced(&dir, 60.0, Some(true), &LidProbe(|| Some(false)), &display)
                .unwrap();
        assert!(!deferred.applied);
        assert!(deferred.deferred);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn daemon_refuses_to_start_when_the_ownership_lock_is_held() {
        let dir = std::env::temp_dir().join(format!(
            "clamshell-daemon-contention-{}",
            std::process::id()
        ));
        let guard = DaemonLock::try_acquire(&dir).unwrap().unwrap();
        let err = run_watch_daemon(&dir, 2).unwrap_err();
        assert!(err.contains("another display-guard daemon already holds the lock"));
        assert!(!crate::state::guard_state_path(&dir).exists());
        drop(guard);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn guard_fail_safe_open_sync_and_user_target_wake_restore() {
        use crate::state::{GuardMachineState, UserBrightnessIntent};
        let disp = MockDisplay::new(0.5, false);

        // 1. Fail-safe on unknown lid (ioreg timeout) skips CoreGraphics completely
        let closed_st = GuardState {
            user_intent: UserBrightnessIntent {
                saved_brightness: 0.8,
                user_target: false,
                user_override_thermal: false,
            },
            machine: GuardMachineState {
                last_lid: "closed".into(),
                last_sleep_ts: 100.0,
                needs_restore: true,
                restore_attempts: 0,
                ..GuardMachineState::default()
            },
        };
        let (s1, changed) = evaluate_guard_tick(None, &closed_st, 110.0, &disp);
        assert!(!changed);
        assert_eq!(s1, closed_st);
        assert_eq!(*disp.display_calls.lock().unwrap(), 0);

        // 2. Steady-state open syncs changed brightness once and skips disk writes when steady
        let open_st = GuardState::default();
        let (st_sync, changed) = evaluate_guard_tick(Some(false), &open_st, 200.0, &disp);
        assert!(changed);
        assert!((st_sync.user_intent.saved_brightness - 0.5).abs() < 1e-6);
        let (st_steady, changed) = evaluate_guard_tick(Some(false), &st_sync, 205.0, &disp);
        assert!(!changed);
        assert_eq!(st_steady, st_sync);

        // 3. Open + awake user brightness sets immediately & updates saved_brightness
        let (st_u1, changed, act1) =
            apply_user_brightness(65.0, Some(false), &st_steady, &disp).unwrap();
        assert!(changed);
        assert!(act1.applied);
        assert_eq!(act1.mode, "applied");
        assert_eq!(act1.percent, Some(65));
        assert_eq!(st_u1.user_intent.saved_brightness, 0.65);

        // 4. Open -> Closed captures 0.65 and sleeps the display
        let (st_c1, changed) = evaluate_guard_tick(Some(true), &st_u1, 300.0, &disp);
        assert!(changed);
        assert_eq!(st_c1.machine.last_lid, "closed");
        assert_eq!(st_c1.user_intent.saved_brightness, 0.65);
        assert!(st_c1.machine.needs_restore);
        assert_eq!(*disp.brightness.lock().unwrap(), Some(0.65));
        assert_eq!(*disp.sleeps.lock().unwrap(), 1);

        // 5. While closed, user sets brightness target to 10% -> zero backlight writes, saves user_target
        disp.writes.lock().unwrap().clear();
        let (st_c2, changed, act2) =
            apply_user_brightness(10.0, Some(true), &st_c1, &disp).unwrap();
        assert!(changed);
        assert!(disp.writes.lock().unwrap().is_empty());
        assert_eq!(act2.mode, "saved_target");
        assert!(act2.deferred);
        assert_eq!(act2.saved_percent, 10);
        assert!(st_c2.user_intent.user_target);

        // 6. Steady-state closed tick with asleep display -> NO disk write, NO extra pmset
        let (st_c3, changed) = evaluate_guard_tick(Some(true), &st_c2, 320.0, &disp);
        assert!(!changed);
        assert_eq!(st_c3.user_intent.saved_brightness, 0.1);
        assert_eq!(*disp.sleeps.lock().unwrap(), 1);

        // 7. Closed -> Open wake-race: tick 1 empty builtins retries on tick 2 and restores exact 10%
        disp.builtins.lock().unwrap().clear();
        let (st_r1, changed) = evaluate_guard_tick(Some(false), &st_c2, 400.0, &disp);
        assert!(changed);
        assert!(st_r1.machine.needs_restore);
        assert_eq!(st_r1.machine.restore_attempts, 1);

        *disp.builtins.lock().unwrap() = vec![1];
        *disp.asleep.lock().unwrap() = Some(false);
        let (st_r2, changed) = evaluate_guard_tick(Some(false), &st_r1, 410.0, &disp);
        assert!(changed);
        assert!(!st_r2.machine.needs_restore);
        assert!(!st_r2.user_intent.user_target);
        assert!((*disp.brightness.lock().unwrap()).unwrap() - 0.1 < 0.001);
    }

    #[test]
    fn lid_open_waits_for_awake_restores_past_low_wake_and_guards_clobber() {
        use crate::state::{GuardMachineState, UserBrightnessIntent};
        let disp = MockDisplay::new(0.78, false);
        let open_st = GuardState::default();

        // 1. Open -> Closed saves 0.78 and sleeps the display
        let (st_closed, changed) = evaluate_guard_tick(Some(true), &open_st, 100.0, &disp);
        assert!(changed);
        assert_eq!(st_closed.user_intent.saved_brightness, 0.78);
        assert!(st_closed.machine.needs_restore);
        assert_eq!(*disp.asleep.lock().unwrap(), Some(true));
        assert_eq!(*disp.brightness.lock().unwrap(), Some(0.78));
        assert!(disp.writes.lock().unwrap().is_empty());
        assert!(guard_wants_fast_poll(&st_closed, 100.0));

        // 2. Lid opens while panel is STILL asleep for 5 ticks -> does NOT write or burn retries
        disp.writes.lock().unwrap().clear();
        let mut st = st_closed;
        for i in 1..=5 {
            let (next, _) = evaluate_guard_tick(Some(false), &st, 110.0 + i as f64, &disp);
            assert_eq!(next.machine.last_lid, "open");
            assert!(next.machine.needs_restore);
            assert_eq!(next.machine.restore_attempts, 0);
            assert!(disp.writes.lock().unwrap().is_empty());
            assert!(guard_is_open_restoring(&next, 110.0 + i as f64));
            st = next;
        }

        // 3. Panel wakes at dim 6% (Auto-Brightness or single F2 tap), AND WindowServer silently
        // drops the first write -> read-back catches it and retries without skipping via cur >= 0.02!
        *disp.asleep.lock().unwrap() = Some(false);
        *disp.brightness.lock().unwrap() = Some(0.06);
        *disp.drop_writes.lock().unwrap() = true;
        let (st_drop, _) = evaluate_guard_tick(Some(false), &st, 116.0, &disp);
        assert!(st_drop.machine.needs_restore);
        assert_eq!(st_drop.machine.restore_attempts, 1);

        // 4. Next tick write sticks -> restores full 0.78 and arms post-restore clobber watch
        *disp.drop_writes.lock().unwrap() = false;
        let (st_ok, changed) = evaluate_guard_tick(Some(false), &st_drop, 116.5, &disp);
        assert!(changed);
        assert!(!st_ok.machine.needs_restore);
        assert_eq!(st_ok.machine.last_restore_ts, 116.5);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.78).abs() < 0.005);
        assert!(guard_is_open_restoring(&st_ok, 118.0));

        // 5. macOS loginwindow/CoreBrightness clobbers brightness back to 0% 2s later -> re-applied!
        *disp.brightness.lock().unwrap() = Some(0.0);
        let (st_guard, _) = evaluate_guard_tick(Some(false), &st_ok, 118.5, &disp);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.78).abs() < 0.005);
        assert_eq!(st_guard.user_intent.saved_brightness, 0.78);

        // 6. User manually adjusts brightness to 50% during watch window -> NOT overridden!
        *disp.brightness.lock().unwrap() = Some(0.50);
        let (st_manual, _) = evaluate_guard_tick(Some(false), &st_guard, 120.0, &disp);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.50).abs() < 0.005);

        // 7. After watch window expires (>6s), open tracking syncs the user's new 50% level
        assert!(!guard_wants_fast_poll(&st_manual, 124.0));
        let (st_synced, changed) = evaluate_guard_tick(Some(false), &st_manual, 124.0, &disp);
        assert!(changed);
        assert!((st_synced.user_intent.saved_brightness - 0.50).abs() < 0.005);

        // 8. If macOS already slept/zeroed display BEFORE our closed tick, saved 0.50 is preserved
        // and needs_restore is armed when undocked so a low/black wake still restores 0.50.
        *disp.asleep.lock().unwrap() = Some(true);
        *disp.brightness.lock().unwrap() = Some(0.0);
        let (st_pre_slept, _) = evaluate_guard_tick(Some(true), &st_synced, 140.0, &disp);
        assert!((st_pre_slept.user_intent.saved_brightness - 0.50).abs() < 0.005);
        assert!(st_pre_slept.machine.needs_restore);

        *disp.asleep.lock().unwrap() = Some(false);
        *disp.brightness.lock().unwrap() = Some(0.0);
        let (st_black_wake, _) = evaluate_guard_tick(Some(false), &st_pre_slept, 150.0, &disp);
        assert!(!st_black_wake.machine.needs_restore);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.50).abs() < 0.005);

        // 9. Explicit low user_target (1%) restores to 1% without arming post-restore watch
        // (must never get bumped up to 20% on subsequent ticks).
        let low_target_st = GuardState {
            user_intent: UserBrightnessIntent {
                saved_brightness: 0.01,
                user_target: true,
                user_override_thermal: false,
            },
            machine: GuardMachineState {
                last_lid: "closed".into(),
                needs_restore: true,
                ..GuardMachineState::default()
            },
        };
        *disp.brightness.lock().unwrap() = Some(0.0);
        let (st_low_ok, _) = evaluate_guard_tick(Some(false), &low_target_st, 200.0, &disp);
        assert!(!st_low_ok.machine.needs_restore);
        assert_eq!(st_low_ok.machine.last_restore_ts, 0.0);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.01).abs() < 0.002);
        let (_, _) = evaluate_guard_tick(Some(false), &st_low_ok, 200.5, &disp);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.01).abs() < 0.002);

        // 10. Dropped write at the 5% dark-room floor is caught by scaled read-back tolerance
        let dark_floor_st = GuardState {
            user_intent: UserBrightnessIntent {
                saved_brightness: 0.05,
                user_target: false,
                user_override_thermal: false,
            },
            machine: GuardMachineState {
                last_lid: "closed".into(),
                needs_restore: true,
                ..GuardMachineState::default()
            },
        };
        *disp.brightness.lock().unwrap() = Some(0.0);
        *disp.drop_writes.lock().unwrap() = true;
        let (st_floor_drop, _) = evaluate_guard_tick(Some(false), &dark_floor_st, 220.0, &disp);
        assert!(st_floor_drop.machine.needs_restore);
        assert_eq!(st_floor_drop.machine.restore_attempts, 1);
        *disp.drop_writes.lock().unwrap() = false;
        let (st_floor_ok, _) = evaluate_guard_tick(Some(false), &st_floor_drop, 220.5, &disp);
        assert!(!st_floor_ok.machine.needs_restore);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.05).abs() < 0.005);
    }

    #[test]
    fn desktop_mac_error_docked_clamshell_and_thermal_cap_restore() {
        use crate::state::UserBrightnessIntent;
        let disp = MockDisplay::new(0.85, false);

        // 1. Desktop Mac (no builtins, lid != closed) returns explicit error on brightness set
        disp.builtins.lock().unwrap().clear();
        *disp.externals.lock().unwrap() = vec![2];
        let st0 = GuardState {
            user_intent: UserBrightnessIntent {
                saved_brightness: 0.75,
                ..UserBrightnessIntent::default()
            },
            ..GuardState::default()
        };
        let desktop_info = read_display_info(&disp, "unknown", &st0);
        assert!(!desktop_info.available);
        assert_eq!(desktop_info.mode, "unavailable");
        assert!(apply_user_brightness(50.0, None, &st0, &disp).is_err());

        // 2. Docked closed-lid MacBook (builtins offline, lid == closed) reports available saved_target
        let docked_info = read_display_info(&disp, "closed", &st0);
        assert!(docked_info.available);
        assert_eq!(docked_info.mode, "saved_target");
        assert_eq!(docked_info.saved_percent, Some(75));
        assert_eq!(docked_info.external_count, 1);

        // 3. Open awake display where DisplayServicesSetBrightness fails -> explicit error (not fake saved_target)
        *disp.builtins.lock().unwrap() = vec![1];
        *disp.externals.lock().unwrap() = vec![];
        *disp.fail_set.lock().unwrap() = true;
        assert!(apply_user_brightness(40.0, Some(false), &st0, &disp).is_err());
        *disp.fail_set.lock().unwrap() = false;

        // 4. Thermal brightness cap under serious pressure + automatic restore on cool-down
        let (st_cap, changed) =
            evaluate_guard_tick_with_thermal(Some(false), "serious", 40, &st0, 500.0, &disp);
        assert!(changed);
        assert!(st_cap.machine.thermal_capped);
        assert_eq!(st_cap.machine.pre_thermal_brightness, Some(0.85));
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.40).abs() < 0.005);

        // 4a. Transient offline builtins during cool-down MUST preserve thermal_capped & pre_thermal_brightness
        disp.builtins.lock().unwrap().clear();
        let (st_offline, changed) =
            evaluate_guard_tick_with_thermal(Some(false), "nominal", 40, &st_cap, 510.0, &disp);
        assert!(!changed);
        assert!(st_offline.machine.thermal_capped);
        assert_eq!(st_offline.machine.pre_thermal_brightness, Some(0.85));

        // 4b. Once builtins come back online & awake, cool-down restores 0.85 and clears cap
        *disp.builtins.lock().unwrap() = vec![1];
        let (st_cool, changed) =
            evaluate_guard_tick_with_thermal(Some(false), "nominal", 40, &st_offline, 520.0, &disp);
        assert!(changed);
        assert!(!st_cool.machine.thermal_capped);
        assert_eq!(st_cool.machine.pre_thermal_brightness, None);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.85).abs() < 0.005);
    }

    #[test]
    fn decoupled_user_thermal_override_unknown_lid_asleep_and_lock_free_sleep() {
        use crate::platform::macos::{HardwareProbe, MemorySummary, StaticHostInfo};
        use crate::policy::CpuTopology;
        use std::path::PathBuf;
        use std::sync::Arc;

        // 1. User brightness override under serious thermal pressure is honored instead of fought
        let disp = MockDisplay::new(0.85, false);
        let st0 = GuardState::default();
        let (st_cap, _) =
            evaluate_guard_tick_with_thermal(Some(false), "serious", 40, &st0, 100.0, &disp);
        assert!(st_cap.machine.thermal_capped);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.40).abs() < 0.005);

        // User explicitly raises brightness to 75% while serious pressure is active
        let (st_ov, changed, act) =
            apply_user_brightness_with_thermal(75.0, Some(false), "serious", &st_cap, &disp)
                .unwrap();
        assert!(changed);
        assert!(act.applied);
        assert!(st_ov.user_intent.user_override_thermal);
        // DP5 does not mutate guard machine fields directly, while summary reports cap lifted
        assert_eq!(st_ov.machine, st_cap.machine);
        assert!(!DisplayGuardSummary::from(&st_ov).thermal_capped);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.75).abs() < 0.005);

        // Next guard tick under serious pressure honors user override & clears internal cap state
        let (st_honored, changed) =
            evaluate_guard_tick_with_thermal(Some(false), "serious", 40, &st_ov, 105.0, &disp);
        assert!(changed);
        assert!(st_honored.user_intent.user_override_thermal);
        assert!(!st_honored.machine.thermal_capped);
        assert_eq!(st_honored.machine.pre_thermal_brightness, None);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.75).abs() < 0.005);

        // Cool-down to nominal clears override without reverting to stale 85%
        let (st_cool, changed) =
            evaluate_guard_tick_with_thermal(Some(false), "nominal", 40, &st_honored, 120.0, &disp);
        assert!(changed);
        assert!(!st_cool.user_intent.user_override_thermal);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.75).abs() < 0.005);

        // Subsequent thermal spike re-enables capping cleanly
        let (st_recap, changed) =
            evaluate_guard_tick_with_thermal(Some(false), "critical", 40, &st_cool, 130.0, &disp);
        assert!(changed);
        assert!(st_recap.machine.thermal_capped);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.40).abs() < 0.005);

        // 2. lid_closed == None while built-in display is asleep MUST defer safely with zero HW writes
        *disp.asleep.lock().unwrap() = Some(true);
        *disp.brightness.lock().unwrap() = Some(0.0);
        disp.writes.lock().unwrap().clear();
        let (st_unknown_asleep, changed, act_defer) =
            apply_user_brightness_with_thermal(80.0, None, "nominal", &st_cool, &disp).unwrap();
        assert!(changed);
        assert!(!act_defer.applied);
        assert!(act_defer.deferred);
        assert_eq!(act_defer.mode, "saved_target");
        assert_eq!(act_defer.saved_percent, 80);
        assert!(st_unknown_asleep.user_intent.user_target);
        assert!(disp.writes.lock().unwrap().is_empty());

        // 3. run_guard_tick_locked MUST drop FileLock BEFORE invoking sleep_display_now()
        struct ClosedProbe;
        impl ProbeBackend for ClosedProbe {
            fn static_host(&self) -> StaticHostInfo {
                StaticHostInfo {
                    hostname: "m".into(),
                    chip: "M".into(),
                    macos_version: "15".into(),
                    cpu_topology: CpuTopology {
                        total: 8,
                        performance_cores: 4,
                        efficiency_cores: 4,
                    },
                }
            }
            fn lid_closed_fast(&self) -> Option<bool> {
                Some(true)
            }
            fn probe_hardware(&self) -> HardwareProbe {
                HardwareProbe {
                    lid_state: "closed".into(),
                    clamshell_causes_sleep: "no".into(),
                    power_source: "ac".into(),
                    battery_pct: Some(100),
                    battery_detail: String::new(),
                    thermal_state: "ok".into(),
                    thermal_pressure: "nominal".into(),
                    temperature_c: Some(41.8),
                    screen_locked: Some(false),
                    display_asleep: Some(true),
                    cpu_speed_limit_pct: None,
                    low_power_mode: "0".into(),
                    memory: MemorySummary {
                        total_gb: 16.0,
                        used_gb: 8.0,
                        compressed_gb: 0.0,
                        used_pct: 50,
                    },
                    load_avg: [1.0, 1.0, 1.0],
                    uptime_seconds: 100,
                    degraded: false,
                }
            }
        }
        struct LockCheckingDisplay {
            data_dir: PathBuf,
            lock_free_during_sleep: Arc<AtomicBool>,
            sleeps: Arc<Mutex<u32>>,
        }
        impl DisplayBackend for LockCheckingDisplay {
            fn get_displays(&self) -> (Vec<u32>, Vec<u32>) {
                (vec![1], vec![])
            }
            fn is_asleep(&self, _id: u32) -> Option<bool> {
                Some(false)
            }
            fn get_brightness(&self, _id: u32) -> Option<f32> {
                Some(0.6)
            }
            fn set_brightness(&self, _id: u32, _level: f32) -> bool {
                true
            }
            fn sleep_display_now(&self) -> bool {
                *self.sleeps.lock().unwrap() += 1;
                let acquired = matches!(FileLock::acquire(&self.data_dir, false), Ok(Some(_)));
                self.lock_free_during_sleep
                    .store(acquired, Ordering::SeqCst);
                true
            }
            fn lock_screen_now(
                &self,
            ) -> Result<crate::platform::display_ffi::LockScreenOutcome, String> {
                Ok(crate::platform::display_ffi::LockScreenOutcome {
                    method: "mock",
                    verified: true,
                })
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "mac-clamshell-guard-lock-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let lock_free = Arc::new(AtomicBool::new(false));
        let sleeps = Arc::new(Mutex::new(0));
        let lock_disp = LockCheckingDisplay {
            data_dir: dir.clone(),
            lock_free_during_sleep: Arc::clone(&lock_free),
            sleeps: Arc::clone(&sleeps),
        };
        let out = run_guard_tick_locked(&dir, &ClosedProbe, &lock_disp).unwrap();
        assert!(out.changed);
        assert_eq!(*sleeps.lock().unwrap(), 1);
        assert!(
            lock_free.load(Ordering::SeqCst),
            "FileLock MUST be released before invoking pmset displaysleepnow"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_open_override_cannot_bypass_real_lid_probe_and_unknown_thermal_preserves_cap() {
        let dir = std::env::temp_dir().join(format!(
            "mac-clamshell-p1-regressions-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let disp = MockDisplay::new(0.7, false);

        // P1 #1: --lid-state open (Some(false)) MUST still probe hardware lid inside FileLock.
        let unknown_lid_probe = LidProbe(|| None);
        let act_unknown =
            set_brightness_synced(&dir, 90.0, Some(false), &unknown_lid_probe, &disp).unwrap();
        assert!(!act_unknown.applied);
        assert!(act_unknown.deferred);
        assert_eq!(act_unknown.mode, "saved_target");
        assert!(disp.writes.lock().unwrap().is_empty());

        let closed_lid_probe = LidProbe(|| Some(true));
        let act_closed =
            set_brightness_synced(&dir, 85.0, Some(false), &closed_lid_probe, &disp).unwrap();
        assert!(!act_closed.applied);
        assert!(act_closed.deferred);
        assert_eq!(act_closed.mode, "saved_target");
        assert!(disp.writes.lock().unwrap().is_empty());

        let open_lid_probe = LidProbe(|| Some(false));
        let act_open =
            set_brightness_synced(&dir, 55.0, Some(false), &open_lid_probe, &disp).unwrap();
        assert!(act_open.applied);
        assert!(!act_open.deferred);
        assert_eq!(act_open.mode, "applied");
        assert_eq!(disp.writes.lock().unwrap().len(), 1);

        // P1 #2: unknown thermal pressure preserves active thermal_capped & pre_thermal_brightness
        *disp.brightness.lock().unwrap() = Some(0.85);
        let (st_cap, _) = evaluate_guard_tick_with_thermal(
            Some(false),
            "serious",
            40,
            &GuardState::default(),
            100.0,
            &disp,
        );
        assert!(st_cap.machine.thermal_capped);
        assert_eq!(st_cap.machine.pre_thermal_brightness, Some(0.85));
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.40).abs() < 0.005);

        let (st_unk, changed_unk) =
            evaluate_guard_tick_with_thermal(Some(false), "unknown", 40, &st_cap, 110.0, &disp);
        assert!(!changed_unk);
        assert!(st_unk.machine.thermal_capped);
        assert_eq!(st_unk.machine.pre_thermal_brightness, Some(0.85));
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.40).abs() < 0.005);

        // Explicitly disabling thermal_cap_pct (0) restores even while thermal is unknown
        let (st_disabled, changed_dis) =
            evaluate_guard_tick_with_thermal(Some(false), "unknown", 0, &st_unk, 120.0, &disp);
        assert!(changed_dis);
        assert!(!st_disabled.machine.thermal_capped);
        assert_eq!(st_disabled.machine.pre_thermal_brightness, None);
        assert!((disp.brightness.lock().unwrap().unwrap() - 0.85).abs() < 0.005);

        // P1 #4: closed lid + external display distinguishes lidClosed, internalOffline, confirmedAsleep
        *disp.externals.lock().unwrap() = vec![2];
        *disp.builtins.lock().unwrap() = vec![1];
        *disp.asleep.lock().unwrap() = Some(false);
        *disp.brightness.lock().unwrap() = Some(0.65);
        let online_closed = read_display_info(&disp, "closed", &GuardState::default());
        assert!(online_closed.lid_closed);
        assert!(!online_closed.internal_offline);
        assert!(!online_closed.confirmed_asleep);
        assert!(!online_closed.asleep);
        assert_eq!(online_closed.percent, Some(65));

        disp.builtins.lock().unwrap().clear();
        let offline_closed = read_display_info(&disp, "closed", &GuardState::default());
        assert!(offline_closed.lid_closed);
        assert!(offline_closed.internal_offline);
        assert!(!offline_closed.confirmed_asleep);
        assert!(!offline_closed.asleep);
        assert_eq!(offline_closed.percent, None);

        *disp.builtins.lock().unwrap() = vec![1];
        *disp.asleep.lock().unwrap() = Some(true);
        let asleep_closed = read_display_info(&disp, "closed", &GuardState::default());
        assert!(asleep_closed.lid_closed);
        assert!(!asleep_closed.internal_offline);
        assert!(asleep_closed.confirmed_asleep);
        assert!(asleep_closed.asleep);

        // P0: closed-lid wake-restore still runs even if macOS dimmed/slept the panel before guard tick
        let dimmed_disp = MockDisplay::new(0.0, true);
        let mut pre_state = GuardState::default();
        pre_state.user_intent.saved_brightness = 0.72;
        let (closed_tick, changed_closed) =
            evaluate_guard_tick(Some(true), &pre_state, 200.0, &dimmed_disp);
        assert!(changed_closed);
        assert!(closed_tick.machine.needs_restore);
        assert!((closed_tick.user_intent.saved_brightness - 0.72).abs() < 0.001);
        *dimmed_disp.asleep.lock().unwrap() = Some(false);
        *dimmed_disp.brightness.lock().unwrap() = Some(0.05);
        let (opened_tick, _) = evaluate_guard_tick(Some(false), &closed_tick, 205.0, &dimmed_disp);
        assert!(!opened_tick.machine.needs_restore);
        assert!((dimmed_disp.brightness.lock().unwrap().unwrap() - 0.72).abs() < 0.005);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_guard_tick_locked_fails_closed_on_corrupt_settings() {
        let dir = std::env::temp_dir().join(format!(
            "mac-clamshell-guard-fail-closed-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        crate::state::ensure_private_dir(&dir).unwrap();
        let settings_file = crate::state::settings_path(&dir);

        for bad_raw in [
            r#"{"guardEnabled": false, broken"#,
            "[1, 2]",
            r#"{"guardEnabled": "false"}"#,
        ] {
            std::fs::write(&settings_file, bad_raw).unwrap();
            let disp = MockDisplay::new(0.6, false);
            let out = run_guard_tick_locked(&dir, &LidProbe(|| Some(true)), &disp).unwrap();
            assert!(out.paused);
            assert!(!out.changed);
            assert!(!out.fast_poll);
            assert!(!out.open_restoring);
            assert!(disp.writes.lock().unwrap().is_empty());
            assert_eq!(*disp.sleeps.lock().unwrap(), 0);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_auto_sleep_re_sleeps_locked_open_display_without_mutating_brightness() {
        let disp = MockDisplay::new(0.72, false);
        let mut st = GuardState::default();
        st.user_intent.saved_brightness = 0.72;

        // 1. Open + locked + awake -> starts 15s timer and requests fast poll (zero sleep yet)
        let p1 = evaluate_guard_tick_plan(
            Some(false),
            Some(true),
            Some(0.2),
            true,
            "nominal",
            0,
            &st,
            100.0,
            &disp,
        );
        assert!(p1.changed);
        assert!(!p1.sleep_display);
        assert_eq!(p1.sleep_reason, None);
        assert_eq!(p1.next.machine.locked_awake_since_ts, 100.0);
        assert!(guard_wants_fast_poll(&p1.next, 100.0));
        assert!(!guard_is_lock_sleeping_with_idle(
            &p1.next,
            100.0,
            Some(0.2)
        ));

        // 2. Before 15.0s (even with large stale HID idle, e.g. Touch ID / notification wake) -> wait
        let p2 = evaluate_guard_tick_plan(
            Some(false),
            Some(true),
            Some(3600.0),
            true,
            "nominal",
            0,
            &p1.next,
            114.5,
            &disp,
        );
        assert!(!p2.changed);
        assert!(!p2.sleep_display);
        assert!(guard_is_lock_sleeping_with_idle(
            &p2.next,
            114.5,
            Some(3600.0)
        ));

        // 3. Unlocking before 15.0s cancels timer cleanly
        let p_unlock = evaluate_guard_tick_plan(
            Some(false),
            Some(false),
            Some(0.0),
            true,
            "nominal",
            0,
            &p2.next,
            114.8,
            &disp,
        );
        assert!(p_unlock.changed);
        assert!(!p_unlock.sleep_display);
        assert_eq!(p_unlock.next.machine.locked_awake_since_ts, 0.0);
        assert!(!guard_wants_fast_poll(&p_unlock.next, 114.8));

        // 4. Re-lock at 120.0 -> at 135.0 (>=15.0s awake, >=15.0s HID idle, >=15.0s debounce) sleeps display ONLY
        let p_relock = evaluate_guard_tick_plan(
            Some(false),
            Some(true),
            Some(0.0),
            true,
            "nominal",
            0,
            &p_unlock.next,
            120.0,
            &disp,
        );
        let p_sleep = evaluate_guard_tick_plan(
            Some(false),
            Some(true),
            Some(15.0),
            true,
            "nominal",
            0,
            &p_relock.next,
            135.0,
            &disp,
        );
        assert!(p_sleep.sleep_display);
        assert_eq!(p_sleep.sleep_reason, Some(GuardSleepReason::LockAutoSleep));
        assert_eq!(p_sleep.next.machine.last_sleep_ts, 135.0);
        assert!(!p_sleep.next.machine.needs_restore);
        assert_eq!(p_sleep.next.user_intent.saved_brightness, 0.72);
        let _ = disp.sleep_display_now();
        assert!(disp.writes.lock().unwrap().is_empty());
        assert_eq!(*disp.brightness.lock().unwrap(), Some(0.72));

        // 5. Once display is asleep, locked_awake_since_ts resets to 0.0 and fast_poll stops
        let p_asleep = evaluate_guard_tick_plan(
            Some(false),
            Some(true),
            Some(15.5),
            true,
            "nominal",
            0,
            &p_sleep.next,
            135.5,
            &disp,
        );
        assert_eq!(p_asleep.next.machine.locked_awake_since_ts, 0.0);
        assert!(!p_asleep.sleep_display);
        assert!(!guard_wants_fast_poll(&p_asleep.next, 135.5));

        // 6. Immediate re-wake at 138.0 respects 15s debounce & 15s lock delay, and lockAutoSleep=false skips completely
        *disp.asleep.lock().unwrap() = Some(false);
        let p_disabled = evaluate_guard_tick_plan(
            Some(false),
            Some(true),
            Some(30.0),
            false,
            "nominal",
            0,
            &p_asleep.next,
            138.0,
            &disp,
        );
        assert_eq!(p_disabled.next.machine.locked_awake_since_ts, 0.0);
        assert!(!p_disabled.sleep_display);

        let p_woke = evaluate_guard_tick_plan(
            Some(false),
            Some(true),
            Some(0.0),
            true,
            "nominal",
            0,
            &p_asleep.next,
            138.0,
            &disp,
        );
        let p_debounced = evaluate_guard_tick_plan(
            Some(false),
            Some(true),
            Some(14.5),
            true,
            "nominal",
            0,
            &p_woke.next,
            152.5,
            &disp,
        );
        assert!(!p_debounced.sleep_display);
        let p_resleep = evaluate_guard_tick_plan(
            Some(false),
            Some(true),
            Some(15.0),
            true,
            "nominal",
            0,
            &p_debounced.next,
            153.0,
            &disp,
        );
        assert!(p_resleep.sleep_display);
        assert_eq!(
            p_resleep.sleep_reason,
            Some(GuardSleepReason::LockAutoSleep)
        );
    }

    #[test]
    fn lock_auto_sleep_defers_during_continuous_hid_input_and_fails_closed_on_unknown_idle() {
        let disp = MockDisplay::new(0.65, false);
        let mut st = GuardState::default();
        st.user_intent.saved_brightness = 0.65;

        // 1. User wakes locked screen at t=100 and keeps typing / moving pointer every few seconds
        let mut cur = evaluate_guard_tick_plan(
            Some(false),
            Some(true),
            Some(0.1),
            true,
            "nominal",
            0,
            &st,
            100.0,
            &disp,
        )
        .next;

        for (t, idle) in [
            (105.0, Some(1.2)),
            (110.0, Some(0.5)),
            (115.0, Some(2.0)),
            (120.0, Some(4.5)),
            (130.0, Some(14.9)),
        ] {
            let plan = evaluate_guard_tick_plan(
                Some(false),
                Some(true),
                idle,
                true,
                "nominal",
                0,
                &cur,
                t,
                &disp,
            );
            assert!(
                !plan.sleep_display,
                "must NOT sleep while user is actively interacting (t={t}, idle={idle:?})"
            );
            cur = plan.next;
        }

        // 2. Missing or non-finite HID idle fails closed (never sleeps blindly)
        for bad_idle in [None, Some(f64::NAN), Some(f64::INFINITY), Some(-5.0)] {
            let plan = evaluate_guard_tick_plan(
                Some(false),
                Some(true),
                bad_idle,
                true,
                "nominal",
                0,
                &cur,
                140.0,
                &disp,
            );
            assert!(
                !plan.sleep_display,
                "must fail closed when HID idle is unavailable/invalid ({bad_idle:?})"
            );
            assert!(!guard_is_lock_sleeping_with_idle(
                &plan.next, 140.0, bad_idle
            ));
        }

        // 3. Once HID input stops for >= 15.0s, lock auto-sleep engages cleanly
        let plan_idle = evaluate_guard_tick_plan(
            Some(false),
            Some(true),
            Some(15.0),
            true,
            "nominal",
            0,
            &cur,
            145.0,
            &disp,
        );
        assert!(plan_idle.sleep_display);
        assert_eq!(
            plan_idle.sleep_reason,
            Some(GuardSleepReason::LockAutoSleep)
        );
        assert_eq!(plan_idle.next.machine.last_sleep_ts, 145.0);
    }

    #[test]
    fn lock_auto_sleep_recheck_aborts_toctou_unlock_and_hid_activity_without_poisoning_state() {
        use std::collections::VecDeque;

        struct ScriptedLockProbe {
            closed: Option<bool>,
            locked_seq: Mutex<VecDeque<Option<bool>>>,
            idle_seq: Mutex<VecDeque<Option<f64>>>,
        }

        impl ScriptedLockProbe {
            fn new(locked: Vec<Option<bool>>, idle: Vec<Option<f64>>) -> Self {
                Self {
                    closed: Some(false),
                    locked_seq: Mutex::new(locked.into()),
                    idle_seq: Mutex::new(idle.into()),
                }
            }
        }

        impl ProbeBackend for ScriptedLockProbe {
            fn static_host(&self) -> StaticHostInfo {
                unreachable!("guard tick only uses fast probes")
            }
            fn probe_hardware(&self) -> HardwareProbe {
                unreachable!("guard tick only uses fast probes")
            }
            fn lid_closed_fast(&self) -> Option<bool> {
                self.closed
            }
            fn screen_locked_fast(&self) -> Option<bool> {
                let mut q = self.locked_seq.lock().unwrap();
                if q.len() > 1 {
                    q.pop_front().unwrap()
                } else {
                    q.front().copied().flatten()
                }
            }
            fn hid_idle_secs_fast(&self) -> Option<f64> {
                let mut q = self.idle_seq.lock().unwrap();
                if q.len() > 1 {
                    q.pop_front().unwrap()
                } else {
                    q.front().copied().flatten()
                }
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "mac-clamshell-lock-toctou-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        // Seed state: already locked & awake for 20s so the next tick plans LockAutoSleep.
        let now = now_epoch_secs();
        let mut seeded = GuardState::default();
        seeded.user_intent.saved_brightness = 0.8;
        seeded.machine.locked_awake_since_ts = now - 20.0;
        seeded.machine.last_sleep_ts = now - 60.0;
        save_guard_state(&dir, &seeded).unwrap();

        // Case A: User unlocks RIGHT between plan evaluation and pre-sleep re-check.
        // 1st screen_locked_fast() inside lock -> Some(true); 2nd inside sleep_display_while -> Some(false)!
        let disp_a = MockDisplay::new(0.8, false);
        let probe_unlock = ScriptedLockProbe::new(
            vec![Some(true), Some(false), Some(false)],
            vec![Some(20.0), Some(20.0)],
        );
        let out_a = run_guard_tick_locked(&dir, &probe_unlock, &disp_a).unwrap();
        assert_eq!(
            *disp_a.sleeps.lock().unwrap(),
            0,
            "unlock right before sleep MUST cancel display sleep"
        );
        assert!(!out_a.lock_sleeping);
        assert!(!out_a.fast_poll);
        let st_a = load_guard_state(&dir);
        assert_eq!(st_a.machine.locked_awake_since_ts, 0.0);
        assert_eq!(
            st_a.machine.last_sleep_ts, seeded.machine.last_sleep_ts,
            "cancelled sleep must NOT poison last_sleep_ts"
        );

        // Case B: User touches keyboard/trackpad RIGHT between plan evaluation and pre-sleep re-check.
        save_guard_state(&dir, &seeded).unwrap();
        let disp_b = MockDisplay::new(0.8, false);
        let probe_hid = ScriptedLockProbe::new(
            vec![Some(true), Some(true), Some(true)],
            vec![Some(20.0), Some(0.1), Some(0.1)],
        );
        let out_b = run_guard_tick_locked(&dir, &probe_hid, &disp_b).unwrap();
        assert_eq!(
            *disp_b.sleeps.lock().unwrap(),
            0,
            "fresh HID input right before sleep MUST cancel display sleep"
        );
        assert!(!out_b.lock_sleeping);
        let st_b = load_guard_state(&dir);
        assert_eq!(st_b.machine.last_sleep_ts, seeded.machine.last_sleep_ts);
        assert_eq!(
            st_b.machine.locked_awake_since_ts,
            seeded.machine.locked_awake_since_ts
        );

        // Case C: Still locked AND still idle >= 15s on re-check -> sleeps display & records last_sleep_ts!
        let disp_c = MockDisplay::new(0.8, false);
        let probe_ok = ScriptedLockProbe::new(vec![Some(true)], vec![Some(20.0)]);
        let out_c = run_guard_tick_locked(&dir, &probe_ok, &disp_c).unwrap();
        assert_eq!(*disp_c.sleeps.lock().unwrap(), 1);
        assert!(out_c.changed);
        assert!(!out_c.lock_sleeping);
        assert!(!out_c.fast_poll);
        let st_c = load_guard_state(&dir);
        assert!(st_c.machine.last_sleep_ts >= now - 1.0);
        assert_eq!(st_c.machine.locked_awake_since_ts, 0.0);

        // Case D: Closed-lid protection still sleeps immediately even when unlocked and HID idle is 0s,
        // while docked external monitor still blocks sleep.
        let disp_closed = MockDisplay::new(0.8, false);
        let plan_closed = evaluate_guard_tick_plan(
            Some(true),
            Some(false),
            Some(0.0),
            true,
            "nominal",
            0,
            &GuardState::default(),
            now,
            &disp_closed,
        );
        assert!(plan_closed.sleep_display);
        assert_eq!(plan_closed.sleep_reason, Some(GuardSleepReason::ClosedLid));

        *disp_closed.externals.lock().unwrap() = vec![2];
        let plan_docked = evaluate_guard_tick_plan(
            Some(true),
            Some(true),
            Some(60.0),
            true,
            "nominal",
            0,
            &GuardState::default(),
            now,
            &disp_closed,
        );
        assert!(!plan_docked.sleep_display);
        assert_eq!(plan_docked.sleep_reason, None);

        // Case E: User unlocks MID-FLIGHT while `sleep_display_while` is polling an external sleep command.
        struct MidFlightAbortDisplay {
            aborted_inflight: AtomicBool,
            sleeps: Mutex<u32>,
        }
        impl DisplayBackend for MidFlightAbortDisplay {
            fn get_displays(&self) -> (Vec<u32>, Vec<u32>) {
                (vec![1], vec![])
            }
            fn is_asleep(&self, _id: u32) -> Option<bool> {
                Some(false)
            }
            fn get_brightness(&self, _id: u32) -> Option<f32> {
                Some(0.8)
            }
            fn set_brightness(&self, _id: u32, _level: f32) -> bool {
                true
            }
            fn sleep_display_now(&self) -> bool {
                *self.sleeps.lock().unwrap() += 1;
                true
            }
            fn sleep_display_while(&self, should_continue: &mut dyn FnMut() -> bool) -> bool {
                if !should_continue() {
                    return false;
                }
                // Second check simulates polling while subprocess is launching -> unlocks mid-flight!
                if !should_continue() {
                    self.aborted_inflight.store(true, Ordering::SeqCst);
                    return false;
                }
                self.sleep_display_now()
            }
            fn lock_screen_now(
                &self,
            ) -> Result<crate::platform::display_ffi::LockScreenOutcome, String> {
                Ok(crate::platform::display_ffi::LockScreenOutcome {
                    method: "mock",
                    verified: true,
                })
            }
        }

        save_guard_state(&dir, &seeded).unwrap();
        let disp_e = MidFlightAbortDisplay {
            aborted_inflight: AtomicBool::new(false),
            sleeps: Mutex::new(0),
        };
        // 1st screen_locked inside lock -> true; 2nd pre-check -> true; 3rd pre-spawn -> true;
        // 4th in-flight check -> false; 5th (even if relocked before cleanup!) -> true!
        let probe_inflight = ScriptedLockProbe::new(
            vec![Some(true), Some(true), Some(true), Some(false), Some(true)],
            vec![Some(20.0), Some(20.0), Some(20.0), Some(20.0)],
        );
        let out_e = run_guard_tick_locked(&dir, &probe_inflight, &disp_e).unwrap();
        assert!(disp_e.aborted_inflight.load(Ordering::SeqCst));
        assert_eq!(*disp_e.sleeps.lock().unwrap(), 0);
        assert!(!out_e.lock_sleeping);
        assert!(!out_e.fast_poll);
        let st_e = load_guard_state(&dir);
        assert_eq!(
            st_e.machine.locked_awake_since_ts, 0.0,
            "observed unlock must invalidate old lock timer even if session relocks before cleanup"
        );
        assert_eq!(st_e.machine.last_sleep_ts, seeded.machine.last_sleep_ts);

        // Case F: Display transitioning to asleep WHILE our own sleep command is in flight must
        // complete normally (persisting last_sleep_ts and clearing locked_awake_since_ts), not abort.
        struct SelfSleepDisplay {
            asleep: Mutex<bool>,
            sleeps: Mutex<u32>,
        }
        impl DisplayBackend for SelfSleepDisplay {
            fn get_displays(&self) -> (Vec<u32>, Vec<u32>) {
                (vec![1], vec![])
            }
            fn is_asleep(&self, _id: u32) -> Option<bool> {
                Some(*self.asleep.lock().unwrap())
            }
            fn get_brightness(&self, _id: u32) -> Option<f32> {
                Some(0.8)
            }
            fn set_brightness(&self, _id: u32, _level: f32) -> bool {
                true
            }
            fn sleep_display_now(&self) -> bool {
                *self.sleeps.lock().unwrap() += 1;
                *self.asleep.lock().unwrap() = true;
                true
            }
            fn sleep_display_while(&self, should_continue: &mut dyn FnMut() -> bool) -> bool {
                if !should_continue() {
                    return false;
                }
                // Simulate pmset putting the display to sleep before try_wait() observes exit.
                *self.asleep.lock().unwrap() = true;
                if !should_continue() {
                    return false;
                }
                *self.sleeps.lock().unwrap() += 1;
                true
            }
            fn lock_screen_now(
                &self,
            ) -> Result<crate::platform::display_ffi::LockScreenOutcome, String> {
                Ok(crate::platform::display_ffi::LockScreenOutcome {
                    method: "mock",
                    verified: true,
                })
            }
        }
        save_guard_state(&dir, &seeded).unwrap();
        let disp_f = SelfSleepDisplay {
            asleep: Mutex::new(false),
            sleeps: Mutex::new(0),
        };
        let probe_f = ScriptedLockProbe::new(vec![Some(true)], vec![Some(20.0)]);
        let out_f = run_guard_tick_locked(&dir, &probe_f, &disp_f).unwrap();
        assert_eq!(*disp_f.sleeps.lock().unwrap(), 1);
        assert!(out_f.changed);
        let st_f = load_guard_state(&dir);
        assert!(st_f.machine.last_sleep_ts >= now - 1.0);
        assert_eq!(st_f.machine.locked_awake_since_ts, 0.0);

        // Case G: Active display-guard-sleep.lock suppresses overlapping duplicate LockAutoSleep
        // while leaving display-guard.lock free for brightness updates.
        save_guard_state(&dir, &seeded).unwrap();
        let held_sleep_lock = FileLock::acquire_sleep_lock(&dir, false).unwrap().unwrap();
        let disp_g = MockDisplay::new(0.8, false);
        let probe_g = ScriptedLockProbe::new(vec![Some(true)], vec![Some(20.0)]);
        let _ = run_guard_tick_locked(&dir, &probe_g, &disp_g).unwrap();
        assert_eq!(*disp_g.sleeps.lock().unwrap(), 0);
        assert!(FileLock::acquire(&dir, false).unwrap().is_some());
        drop(held_sleep_lock);

        // Case H: Cancelled initial ClosedLid revalidation restores last_lid and last_sleep_ts
        // so the next confirmed-closed tick immediately retries.
        struct FlakyClosedProbe(Mutex<VecDeque<Option<bool>>>);
        impl ProbeBackend for FlakyClosedProbe {
            fn static_host(&self) -> StaticHostInfo {
                unreachable!()
            }
            fn probe_hardware(&self) -> HardwareProbe {
                unreachable!()
            }
            fn lid_closed_fast(&self) -> Option<bool> {
                let mut q = self.0.lock().unwrap();
                if q.len() > 1 {
                    q.pop_front().unwrap()
                } else {
                    q.front().copied().flatten()
                }
            }
        }
        let open_state = GuardState::default();
        save_guard_state(&dir, &open_state).unwrap();
        let disp_h = MockDisplay::new(0.7, false);
        let probe_h = FlakyClosedProbe(Mutex::new(VecDeque::from([Some(true), None])));
        let _ = run_guard_tick_locked(&dir, &probe_h, &disp_h).unwrap();
        assert_eq!(*disp_h.sleeps.lock().unwrap(), 0);
        let st_h = load_guard_state(&dir);
        assert_eq!(st_h.machine.last_lid, "open");
        assert_eq!(st_h.machine.last_sleep_ts, 0.0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_auto_sleep_eliminates_polling_phase_lag_and_handles_wake_and_relock_origins() {
        let disp = MockDisplay::new(0.75, false);
        let mut st = GuardState::default();
        st.user_intent.saved_brightness = 0.75;

        // 1. Active user lock at t=100.0 (display on since t=10.0), first guard tick arrives
        //    at t=104.4 (4.4s phase lag): anchors at 100.0, enters 11s follow-up window, and
        //    sleeps right at t=115.0 (exact 15.0s after lock, NOT 119.4s).
        let p1 = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(4.4),
            Some(100.0),
            Some(10.0),
            true,
            "nominal",
            0,
            &st,
            104.4,
            &disp,
        );
        assert!(p1.changed);
        assert!(!p1.sleep_display);
        assert_eq!(p1.next.machine.locked_awake_since_ts, 100.0);
        assert!(guard_is_lock_sleeping_with_idle(&p1.next, 104.4, Some(4.4)));

        // Sub-second clock/timebase jitter on subsequent tick must NOT mark state changed.
        let p1_jitter = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(9.4),
            Some(100.0),
            Some(10.004),
            true,
            "nominal",
            0,
            &p1.next,
            109.4,
            &disp,
        );
        assert!(!p1_jitter.changed);
        assert!(!p1_jitter.sleep_display);
        assert_eq!(p1_jitter.next.machine.locked_awake_since_ts, 100.0);

        let p_sleep = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(15.0),
            Some(100.0),
            Some(10.0),
            true,
            "nominal",
            0,
            &p1_jitter.next,
            115.0,
            &disp,
        );
        assert!(p_sleep.sleep_display);
        assert_eq!(p_sleep.sleep_reason, Some(GuardSleepReason::LockAutoSleep));
        assert_eq!(p_sleep.next.machine.last_sleep_ts, 115.0);

        // 2. Notification wakes an already-locked sleeping display at t=1000.0 while lock started
        //    at t=100.0 and HID idle is stale (3600s): display_on_ts (1000.0) wins so it waits
        //    the full 15s from wake (t=1015.0) instead of sleeping early at t=1004.0.
        let mut after_sleep = p_sleep.next.clone();
        after_sleep.machine.locked_awake_since_ts = 0.0;
        let p_wake = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(3600.0),
            Some(100.0),
            Some(1000.0),
            true,
            "nominal",
            0,
            &after_sleep,
            1004.0,
            &disp,
        );
        assert!(!p_wake.sleep_display);
        assert_eq!(p_wake.next.machine.locked_awake_since_ts, 1000.0);
        assert!(guard_is_lock_sleeping_with_idle(
            &p_wake.next,
            1004.0,
            Some(3600.0)
        ));
        let p_wake_early = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(3610.5),
            Some(100.0),
            Some(1000.0),
            true,
            "nominal",
            0,
            &p_wake.next,
            1014.5,
            &disp,
        );
        assert!(!p_wake_early.sleep_display);
        let p_wake_due = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(3611.0),
            Some(100.0),
            Some(1000.0),
            true,
            "nominal",
            0,
            &p_wake_early.next,
            1015.0,
            &disp,
        );
        assert!(p_wake_due.sleep_display);

        // 3. Intel fallback (display_on_ts = None):
        //    (a) Fresh lock (< 15s old, after last_sleep_ts) eliminates polling lag cleanly.
        let p_intel_fresh = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(6.0),
            Some(2000.0),
            None,
            true,
            "nominal",
            0,
            &after_sleep,
            2006.0,
            &disp,
        );
        assert!(!p_intel_fresh.sleep_display);
        assert_eq!(p_intel_fresh.next.machine.locked_awake_since_ts, 2000.0);
        assert!(guard_is_lock_sleeping_with_idle(
            &p_intel_fresh.next,
            2006.0,
            Some(6.0)
        ));

        //    (b) Stale lock (>= 15s old without display_on_ts proof) fails safe to `now`.
        let p_intel_stale = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(3600.0),
            Some(1500.0),
            None,
            true,
            "nominal",
            0,
            &after_sleep,
            2006.0,
            &disp,
        );
        assert!(!p_intel_stale.sleep_display);
        assert_eq!(p_intel_stale.next.machine.locked_awake_since_ts, 2006.0);

        // 4. Mid-window unlock + relock between ticks advances locked_awake_since_ts to the new
        //    lock timestamp so the old lock session can never cause premature sleep.
        let p_relock_mid = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(15.0),
            Some(2012.0),
            Some(10.0),
            true,
            "nominal",
            0,
            &p_intel_fresh.next,
            2015.5,
            &disp,
        );
        assert!(p_relock_mid.changed);
        assert!(!p_relock_mid.sleep_display);
        assert_eq!(p_relock_mid.next.machine.locked_awake_since_ts, 2012.0);

        // 5. Stale kernel timestamps predating last_sleep_ts fail safe to `now` (no retry loop).
        let p_predates_sleep = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(30.0),
            Some(100.0),
            Some(10.0),
            true,
            "nominal",
            0,
            &after_sleep,
            135.0,
            &disp,
        );
        assert!(!p_predates_sleep.sleep_display);
        assert_eq!(p_predates_sleep.next.machine.locked_awake_since_ts, 135.0);

        // 6. Intel (no display-on ts): observed display sleep while locked prevents backdating
        //    a subsequent notification wake to the earlier lock timestamp.
        let disp_asleep = MockDisplay::new(0.75, false);
        let p_lock_100 = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(4.0),
            Some(100.0),
            None,
            true,
            "nominal",
            0,
            &GuardState::default(),
            104.0,
            &disp_asleep,
        );
        assert_eq!(p_lock_100.next.machine.locked_awake_since_ts, 100.0);
        *disp_asleep.asleep.lock().unwrap() = Some(true);
        let p_obs_sleep = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(9.0),
            Some(100.0),
            None,
            true,
            "nominal",
            0,
            &p_lock_100.next,
            109.0,
            &disp_asleep,
        );
        assert_eq!(p_obs_sleep.next.machine.locked_awake_since_ts, 0.0);
        assert_eq!(
            p_obs_sleep.next.machine.last_locked_display_asleep_ts,
            109.0
        );
        // Steady-state asleep poll does not rewrite disk state.
        let p_obs_sleep_again = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(12.0),
            Some(100.0),
            None,
            true,
            "nominal",
            0,
            &p_obs_sleep.next,
            112.0,
            &disp_asleep,
        );
        assert!(!p_obs_sleep_again.changed);
        // Notification wakes panel at 113; awake poll at 114 starts at 114 (NOT 100!).
        *disp_asleep.asleep.lock().unwrap() = Some(false);
        let p_intel_notif_wake = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(14.0),
            Some(100.0),
            None,
            true,
            "nominal",
            0,
            &p_obs_sleep.next,
            114.0,
            &disp_asleep,
        );
        assert!(!p_intel_notif_wake.sleep_display);
        assert_eq!(p_intel_notif_wake.next.machine.locked_awake_since_ts, 114.0);
        // With Apple Silicon display-on ts = 113 > 109, wake still anchors precisely to 113.
        let p_as_notif_wake = evaluate_guard_tick_plan_with_origins(
            Some(false),
            Some(true),
            Some(14.0),
            Some(100.0),
            Some(113.0),
            true,
            "nominal",
            0,
            &p_obs_sleep.next,
            114.0,
            &disp_asleep,
        );
        assert!(!p_as_notif_wake.sleep_display);
        assert_eq!(p_as_notif_wake.next.machine.locked_awake_since_ts, 113.0);

        // 7. Pre-sleep TOCTOU barrier aborts cleanly on relock OR newer display wake, preserves
        //    a newer timer written by a concurrent tick, and submits sleep once when unchanged.
        struct OriginToctouProbe {
            now: f64,
            lock_calls: Mutex<u32>,
            disp_calls: Mutex<u32>,
            relock_on_second: bool,
            rewake_on_second: bool,
            concurrent_newer_timer_dir: Option<std::path::PathBuf>,
        }
        impl ProbeBackend for OriginToctouProbe {
            fn static_host(&self) -> StaticHostInfo {
                unreachable!()
            }
            fn probe_hardware(&self) -> HardwareProbe {
                unreachable!()
            }
            fn lid_closed_fast(&self) -> Option<bool> {
                Some(false)
            }
            fn screen_locked_fast(&self) -> Option<bool> {
                Some(true)
            }
            fn hid_idle_secs_fast(&self) -> Option<f64> {
                Some(20.0)
            }
            fn screen_locked_since_ts_fast(&self) -> Option<f64> {
                let mut c = self.lock_calls.lock().unwrap();
                *c += 1;
                if *c == 1 || !self.relock_on_second {
                    Some(self.now - 20.0)
                } else {
                    if let Some(dir) = &self.concurrent_newer_timer_dir {
                        // Simulate a concurrent tick persisting the fresh relock timer before
                        // this cancelled tick reacquires FileLock.
                        let mut st = load_guard_state(dir);
                        st.machine.locked_awake_since_ts = self.now - 0.5;
                        let _ = save_guard_state(dir, &st);
                    }
                    Some(self.now - 0.5)
                }
            }
            fn builtin_display_on_ts_fast(&self) -> Option<f64> {
                let mut c = self.disp_calls.lock().unwrap();
                *c += 1;
                if *c == 1 || !self.rewake_on_second {
                    Some(self.now - 300.0)
                } else {
                    Some(self.now - 0.5)
                }
            }
        }
        let live_now = now_epoch_secs();

        // 7a. Unchanged control submits sleep once.
        let dir_ctrl = std::env::temp_dir().join(format!(
            "mac-clamshell-origin-toctou-ctrl-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir_ctrl);
        let disp_ctrl = MockDisplay::new(0.75, false);
        let probe_ctrl = OriginToctouProbe {
            now: live_now,
            lock_calls: Mutex::new(0),
            disp_calls: Mutex::new(0),
            relock_on_second: false,
            rewake_on_second: false,
            concurrent_newer_timer_dir: None,
        };
        let _ = run_guard_tick_locked(&dir_ctrl, &probe_ctrl, &disp_ctrl).unwrap();
        assert_eq!(*disp_ctrl.sleeps.lock().unwrap(), 1);
        assert!(*probe_ctrl.lock_calls.lock().unwrap() >= 2);
        let _ = std::fs::remove_dir_all(&dir_ctrl);

        // 7b. Relock between planning and submission aborts and clears the cancelled timer.
        let dir_relock = std::env::temp_dir().join(format!(
            "mac-clamshell-relock-origin-toctou-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir_relock);
        let disp_relock = MockDisplay::new(0.75, false);
        let probe_relock = OriginToctouProbe {
            now: live_now,
            lock_calls: Mutex::new(0),
            disp_calls: Mutex::new(0),
            relock_on_second: true,
            rewake_on_second: false,
            concurrent_newer_timer_dir: None,
        };
        let out_relock = run_guard_tick_locked(&dir_relock, &probe_relock, &disp_relock).unwrap();
        assert_eq!(*disp_relock.sleeps.lock().unwrap(), 0);
        assert_eq!(*probe_relock.lock_calls.lock().unwrap(), 2);
        assert!(!out_relock.lock_sleeping);
        assert_eq!(
            load_guard_state(&dir_relock).machine.locked_awake_since_ts,
            0.0
        );
        let _ = std::fs::remove_dir_all(&dir_relock);

        // 7c. Newer display wake between planning and submission aborts cleanly.
        let dir_wake = std::env::temp_dir().join(format!(
            "mac-clamshell-wake-origin-toctou-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir_wake);
        let disp_wake = MockDisplay::new(0.75, false);
        let probe_wake = OriginToctouProbe {
            now: live_now,
            lock_calls: Mutex::new(0),
            disp_calls: Mutex::new(0),
            relock_on_second: false,
            rewake_on_second: true,
            concurrent_newer_timer_dir: None,
        };
        let out_wake = run_guard_tick_locked(&dir_wake, &probe_wake, &disp_wake).unwrap();
        assert_eq!(*disp_wake.sleeps.lock().unwrap(), 0);
        assert_eq!(*probe_wake.disp_calls.lock().unwrap(), 2);
        assert!(!out_wake.lock_sleeping);
        let _ = std::fs::remove_dir_all(&dir_wake);

        // 7d. Cancelling an old plan preserves a newer timer persisted concurrently by another tick.
        let dir_race = std::env::temp_dir().join(format!(
            "mac-clamshell-newer-timer-toctou-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir_race);
        let disp_race = MockDisplay::new(0.75, false);
        let probe_race = OriginToctouProbe {
            now: live_now,
            lock_calls: Mutex::new(0),
            disp_calls: Mutex::new(0),
            relock_on_second: true,
            rewake_on_second: false,
            concurrent_newer_timer_dir: Some(dir_race.clone()),
        };
        let _ = run_guard_tick_locked(&dir_race, &probe_race, &disp_race).unwrap();
        assert_eq!(*disp_race.sleeps.lock().unwrap(), 0);
        let preserved = load_guard_state(&dir_race).machine.locked_awake_since_ts;
        assert!(
            (preserved - (live_now - 0.5)).abs() < 0.01,
            "must preserve concurrent newer timer, got {preserved}"
        );
        let _ = std::fs::remove_dir_all(&dir_race);
    }
}
