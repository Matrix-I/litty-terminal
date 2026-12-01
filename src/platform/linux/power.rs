//! CPU power setting the CLI benchmarks report next to their limits
//! (ISSUE-015, decision D8).

use std::path::Path;

/// The CPU's energy/performance setting: `energy_performance_preference`
/// when the cpufreq driver has one (intel_pstate, amd-pstate: what the
/// desktop power profile changes), else the cpufreq governor. `None` when
/// neither can be read (no cpufreq, as in many VMs and containers).
pub fn cpu_power_setting() -> Option<String> {
    read_cpu_power_setting(Path::new("/sys/devices/system/cpu/cpu0/cpufreq"))
}

fn read_cpu_power_setting(cpufreq: &Path) -> Option<String> {
    ["energy_performance_preference", "scaling_governor"].iter().find_map(|name| {
        let value = std::fs::read_to_string(cpufreq.join(name)).ok()?;
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpufreq_dir(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("litty-cpufreq-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, body) in files {
            std::fs::write(dir.join(file), body).unwrap();
        }
        dir
    }

    #[test]
    fn the_energy_preference_wins_over_the_governor() {
        let dir = cpufreq_dir("epp", &[
            ("energy_performance_preference", "balance_performance\n"),
            ("scaling_governor", "powersave\n"),
        ]);
        assert_eq!(read_cpu_power_setting(&dir).as_deref(), Some("balance_performance"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn without_an_energy_preference_the_governor_is_reported() {
        let dir = cpufreq_dir("governor", &[("scaling_governor", "performance\n")]);
        assert_eq!(read_cpu_power_setting(&dir).as_deref(), Some("performance"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_empty_energy_preference_falls_back_to_the_governor() {
        let dir = cpufreq_dir("empty-epp", &[
            ("energy_performance_preference", "\n"),
            ("scaling_governor", "schedutil\n"),
        ]);
        assert_eq!(read_cpu_power_setting(&dir).as_deref(), Some("schedutil"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_empty_or_missing_cpufreq_reports_nothing() {
        let dir = cpufreq_dir("empty", &[("energy_performance_preference", "\n")]);
        assert_eq!(read_cpu_power_setting(&dir), None);
        assert_eq!(read_cpu_power_setting(&dir.join("missing")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
