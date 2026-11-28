use crate::i18n::Lang;
use crate::state::Settings;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub use crate::platform::macos::CpuTopology;

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub profile: String,
    pub auto_profile: String,
    pub mode_source: String,
    pub max_jobs: u32,
    pub taskpolicy: String,
    pub nice_level: i32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub jobs_overridden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileJobs {
    pub normal: u32,
    pub utility: u32,
    pub eco: u32,
    pub strict: u32,
    pub auto_eco: u32,
}

pub fn compute_profile_jobs(topo: &CpuTopology, battery_pct: Option<u32>) -> ProfileJobs {
    ProfileJobs {
        normal: apply_profile_defaults("normal", topo, battery_pct, false).1,
        utility: apply_profile_defaults("utility", topo, battery_pct, false).1,
        eco: apply_profile_defaults("eco", topo, battery_pct, false).1,
        strict: apply_profile_defaults("strict", topo, battery_pct, false).1,
        auto_eco: apply_profile_defaults("eco", topo, battery_pct, true).1,
    }
}

pub fn policy_settings_signature(settings: &Settings) -> String {
    format!(
        "{}|{}|{}",
        settings.mode_override, settings.max_jobs_override, settings.ac_closed_profile
    )
}

/// Apply canonical profile defaults (max_jobs, taskpolicy, nice_level).
pub fn apply_profile_defaults(
    profile: &str,
    topo: &CpuTopology,
    battery_pct: Option<u32>,
    respect_low_batt: bool,
) -> (String, u32, String, i32) {
    let total = topo.total.max(1);
    let is_hetero = topo.is_heterogeneous();

    match profile {
        "strict" => ("strict".to_string(), 1, "-b".to_string(), 19),
        "eco" => {
            let mut max_jobs = if is_hetero {
                topo.efficiency_cores.clamp(1, 2)
            } else if total >= 4 {
                2
            } else {
                1
            };
            if respect_low_batt && battery_pct.map(|p| p <= 20).unwrap_or(false) {
                max_jobs = 1;
            }
            ("eco".to_string(), max_jobs, "-c background".to_string(), 15)
        }
        "utility" => {
            let max_jobs = if is_hetero {
                topo.efficiency_cores.max(1).clamp(2, 4)
            } else {
                (total / 2).max(2).min(total)
            };
            (
                "utility".to_string(),
                max_jobs,
                "-c utility".to_string(),
                10,
            )
        }
        _ => ("normal".to_string(), total, String::new(), 0),
    }
}

pub fn compute_policy(
    lid_state: &str,
    power_source: &str,
    battery_pct: Option<u32>,
    thermal_state: &str,
    topo: &CpuTopology,
    settings: &Settings,
) -> Policy {
    let thermal_throttled = matches!(thermal_state, "warn" | "serious" | "critical");
    let auto_profile = if thermal_throttled {
        "strict".to_string()
    } else if lid_state == "closed" && power_source == "battery" {
        "eco".to_string()
    } else if lid_state == "closed" {
        if settings.ac_closed_profile == "eco" {
            "eco".to_string()
        } else {
            "utility".to_string()
        }
    } else {
        "normal".to_string()
    };

    let (requested, mode_source, respect_low_batt) =
        if !settings.mode_override.is_empty() && settings.mode_override != "auto" {
            (settings.mode_override.as_str(), "manual", false)
        } else {
            (auto_profile.as_str(), "auto", true)
        };

    let (profile, mut max_jobs, taskpolicy, nice_level) =
        apply_profile_defaults(requested, topo, battery_pct, respect_low_batt);

    let jobs_overridden = settings.max_jobs_override > 0;
    if jobs_overridden {
        max_jobs = settings.max_jobs_override.min(topo.total.max(1));
    }

    Policy {
        profile,
        auto_profile,
        mode_source: mode_source.to_string(),
        max_jobs,
        taskpolicy,
        nice_level,
        jobs_overridden,
    }
}

pub fn build_env_vars(policy: &Policy) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if policy.profile == "normal" && !policy.jobs_overridden {
        return map;
    }
    let j = policy.max_jobs.to_string();
    map.insert("MAKEFLAGS".to_string(), format!("-j{j}"));
    for key in [
        "CARGO_BUILD_JOBS",
        "CMAKE_BUILD_PARALLEL_LEVEL",
        "NINJAJOBS",
        "OMP_NUM_THREADS",
        "OPENBLAS_NUM_THREADS",
        "MKL_NUM_THREADS",
        "VECLIB_MAXIMUM_THREADS",
        "RAYON_NUM_THREADS",
        "UV_THREADPOOL_SIZE",
        "GOMAXPROCS",
        "PYTEST_XDIST_AUTO_NUM_WORKERS",
    ] {
        map.insert(key.to_string(), j.clone());
    }
    map
}

pub fn state_signature(
    lid_state: &str,
    power_source: &str,
    thermal_state: &str,
    policy: &Policy,
) -> String {
    format!(
        "{lid_state}|{power_source}|{thermal_state}|{}|{}|{}",
        policy.profile, policy.max_jobs, policy.mode_source
    )
}

pub fn format_lid(lid_state: &str, lang: Lang) -> &'static str {
    match (lang, lid_state) {
        (Lang::ZhCn, "closed") => "合盖",
        (Lang::ZhCn, "open") => "开盖",
        (Lang::ZhCn, _) => "未知",
        (Lang::En, "closed") => "closed",
        (Lang::En, "open") => "open",
        (Lang::En, _) => "unknown",
    }
}

pub fn format_power(power_source: &str, battery_pct: Option<u32>, lang: Lang) -> String {
    match (lang, power_source, battery_pct) {
        (Lang::ZhCn, "battery", Some(p)) => format!("电池 {p}%"),
        (Lang::ZhCn, "battery", None) => "电池供电".to_string(),
        (Lang::ZhCn, "ac", Some(p)) => format!("外接电源 {p}%"),
        (Lang::ZhCn, "ac", None) => "外接电源".to_string(),
        (Lang::ZhCn, _, _) => "未知电源".to_string(),
        (Lang::En, "battery", Some(p)) => format!("Battery {p}%"),
        (Lang::En, "battery", None) => "Battery".to_string(),
        (Lang::En, "ac", Some(p)) => format!("AC Power {p}%"),
        (Lang::En, "ac", None) => "AC Power".to_string(),
        (Lang::En, _, _) => "Unknown power".to_string(),
    }
}

pub fn format_topology(topo: &CpuTopology, lang: Lang) -> String {
    if topo.is_heterogeneous() {
        match lang {
            Lang::ZhCn => format!(
                "{} 核 ({} 性能核 + {} 能效核)",
                topo.total, topo.performance_cores, topo.efficiency_cores
            ),
            Lang::En => format!(
                "{} cores ({} P-cores + {} E-cores)",
                topo.total, topo.performance_cores, topo.efficiency_cores
            ),
        }
    } else {
        match lang {
            Lang::ZhCn => format!("{} 核", topo.total),
            Lang::En => format!("{} cores", topo.total),
        }
    }
}

pub fn format_topology_compact(topo: &CpuTopology) -> String {
    if topo.is_heterogeneous() {
        format!("{}P+{}E", topo.performance_cores, topo.efficiency_cores)
    } else {
        format!("{} cores", topo.total)
    }
}

pub fn format_profile_name(profile: &str, lang: Lang) -> &'static str {
    match (lang, profile) {
        (Lang::ZhCn, "strict") => "严格",
        (Lang::ZhCn, "eco") => "节能",
        (Lang::ZhCn, "utility") => "控温",
        (Lang::ZhCn, _) => "正常",
        (Lang::En, "strict") => "Strict",
        (Lang::En, "eco") => "Eco",
        (Lang::En, "utility") => "Cool",
        (Lang::En, _) => "Normal",
    }
}

pub fn format_thermal(
    thermal_state: &str,
    thermal_pressure: &str,
    temperature_c: Option<f64>,
    cpu_speed_limit_pct: Option<u32>,
    lang: Lang,
) -> String {
    let p_str = match (lang, thermal_pressure) {
        (Lang::ZhCn, "unknown") => "未知",
        (Lang::ZhCn, "nominal") => "正常",
        (Lang::ZhCn, "fair") => "偏热",
        (Lang::ZhCn, "serious") => "过热降频",
        (Lang::ZhCn, "critical") => "严重过热",
        (Lang::ZhCn, _) => {
            if thermal_state == "warn" {
                "过热降频"
            } else if thermal_state == "unknown" {
                "未知"
            } else {
                "正常"
            }
        }
        (Lang::En, "unknown") => "unknown",
        (Lang::En, "nominal") => "Nominal",
        (Lang::En, "fair") => "Warm",
        (Lang::En, "serious") => "Throttling",
        (Lang::En, "critical") => "Critical",
        (Lang::En, _) => {
            if thermal_state == "warn" {
                "Throttling"
            } else if thermal_state == "unknown" {
                "unknown"
            } else {
                "Nominal"
            }
        }
    };
    let mut out = match temperature_c.filter(|t| t.is_finite()) {
        Some(c) => format!("{p_str} · {c:.1}°C"),
        None => p_str.to_string(),
    };
    if let Some(pct) = cpu_speed_limit_pct {
        match lang {
            Lang::ZhCn => out.push_str(&format!(" · CPU 限速 {pct}%")),
            Lang::En => out.push_str(&format!(" · CPU capped at {pct}%")),
        }
    }
    out
}

pub fn format_profile(policy: &Policy, topo: &CpuTopology, lang: Lang) -> String {
    let hetero = topo.is_heterogeneous();
    match (lang, policy.profile.as_str(), hetero) {
        (Lang::ZhCn, "strict", true) => "严格：仅用能效核，一次 1 个任务".to_string(),
        (Lang::ZhCn, "strict", false) => "严格：后台优先级，一次 1 个任务".to_string(),
        (Lang::ZhCn, "eco", true) => {
            format!("节能：仅用能效核，最多 {} 个任务", policy.max_jobs)
        }
        (Lang::ZhCn, "eco", false) => {
            format!("节能：后台优先级，最多 {} 个任务", policy.max_jobs)
        }
        (Lang::ZhCn, "utility", _) => {
            format!("控温：降低优先级，最多 {} 个任务", policy.max_jobs)
        }
        (Lang::ZhCn, _, _) => format!("正常：最多 {} 个任务", policy.max_jobs),
        (Lang::En, "strict", true) => "Strict: efficiency cores, 1 job at a time".to_string(),
        (Lang::En, "strict", false) => "Strict: background priority, 1 job at a time".to_string(),
        (Lang::En, "eco", true) => {
            format!("Eco: efficiency cores, up to {} jobs", policy.max_jobs)
        }
        (Lang::En, "eco", false) => {
            format!("Eco: background priority, up to {} jobs", policy.max_jobs)
        }
        (Lang::En, "utility", _) => {
            format!("Cool: lower priority, up to {} jobs", policy.max_jobs)
        }
        (Lang::En, _, _) => format!("Normal: up to {} jobs", policy.max_jobs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m1_pro() -> CpuTopology {
        CpuTopology {
            total: 8,
            performance_cores: 6,
            efficiency_cores: 2,
        }
    }

    #[test]
    fn policy_matrix_covers_apple_silicon_intel_and_thermal_pressure() {
        let topo = m1_pro();
        let def = Settings::default();

        // Closed + battery 90% -> eco, 2 jobs
        let p = compute_policy("closed", "battery", Some(90), "ok", &topo, &def);
        assert_eq!(p.profile, "eco");
        assert_eq!(p.max_jobs, 2);
        assert_eq!(p.taskpolicy, "-c background");
        assert_eq!(p.nice_level, 15);
        let envs = build_env_vars(&p);
        assert_eq!(envs.get("NINJAJOBS").map(String::as_str), Some("2"));
        assert_eq!(
            envs.get("PYTEST_XDIST_AUTO_NUM_WORKERS")
                .map(String::as_str),
            Some("2")
        );

        // Closed + low battery 15% -> eco, 1 job
        let p = compute_policy("closed", "battery", Some(15), "ok", &topo, &def);
        assert_eq!(p.profile, "eco");
        assert_eq!(p.max_jobs, 1);

        // Closed + AC -> utility, 2..4 jobs
        let p = compute_policy("closed", "ac", Some(100), "ok", &topo, &def);
        assert_eq!(p.profile, "utility");
        assert_eq!(p.max_jobs, 2);
        assert_eq!(p.taskpolicy, "-c utility");

        // Large Apple Silicon (6 E-cores) clamps utility to 4
        let big = CpuTopology {
            total: 16,
            performance_cores: 10,
            efficiency_cores: 6,
        };
        let p = compute_policy("closed", "ac", Some(100), "ok", &big, &def);
        assert_eq!(p.max_jobs, 4);

        // Intel Mac homogeneous 16 cores -> utility = max(2, 16 / 2) = 8, says Background QoS + nice on eco
        let intel = CpuTopology {
            total: 16,
            performance_cores: 0,
            efficiency_cores: 0,
        };
        let p_intel_u = compute_policy("closed", "ac", Some(100), "ok", &intel, &def);
        assert_eq!(p_intel_u.profile, "utility");
        assert_eq!(p_intel_u.max_jobs, 8);
        assert_eq!(format_topology(&intel, Lang::En), "16 cores");

        let p_intel_eco = compute_policy("closed", "battery", Some(85), "ok", &intel, &def);
        let desc_en = format_profile(&p_intel_eco, &intel, Lang::En);
        assert!(desc_en.contains("background priority"));
        assert!(!desc_en.contains("E-Core"));

        // Serious / critical thermal pressure -> strict regardless of lid open
        for therm in ["warn", "serious", "critical"] {
            let p = compute_policy("open", "ac", Some(100), therm, &topo, &def);
            assert_eq!(p.profile, "strict");
            assert_eq!(p.max_jobs, 1);
            assert_eq!(p.taskpolicy, "-b");
            assert_eq!(p.nice_level, 19);
        }

        // Manual override + clamped maxJobsOverride (enforces concurrency env vars even in Normal mode)
        let manual = Settings {
            mode_override: "normal".into(),
            max_jobs_override: 64,
            ac_closed_profile: "eco".into(),
            ..Settings::default()
        };
        let p = compute_policy("closed", "battery", Some(10), "warn", &topo, &manual);
        assert_eq!(p.profile, "normal");
        assert_eq!(p.auto_profile, "strict");
        assert_eq!(p.mode_source, "manual");
        assert_eq!(p.max_jobs, 8);
        assert!(p.jobs_overridden);
        let manual_envs = build_env_vars(&p);
        assert_eq!(
            manual_envs.get("MAKEFLAGS").map(String::as_str),
            Some("-j8")
        );
        assert_eq!(
            manual_envs.get("CARGO_BUILD_JOBS").map(String::as_str),
            Some("8")
        );

        let normal_unthrottled = Settings {
            mode_override: "normal".into(),
            max_jobs_override: 0,
            ..Settings::default()
        };
        let p_free = compute_policy("open", "ac", Some(100), "ok", &topo, &normal_unthrottled);
        assert!(!p_free.jobs_overridden);
        assert!(build_env_vars(&p_free).is_empty());
    }
}
