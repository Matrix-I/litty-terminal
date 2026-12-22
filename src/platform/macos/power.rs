//! CPU power setting the CLI benchmarks report next to their limits.

use super::objc::*;

/// The Low Power Mode state, which caps the CPU speed: `low-power` when it is
/// on, else `performance`, the setting the benchmark limits assume. `None`
/// before macOS 12, which cannot be asked.
pub fn cpu_power_setting() -> Option<String> {
    low_power_mode().map(|on| setting_name(on).to_owned())
}

fn setting_name(low_power_mode: bool) -> &'static str {
    if low_power_mode { "low-power" } else { "performance" }
}

fn low_power_mode() -> Option<bool> {
    autoreleasepool(|| {
        // SAFETY: NSProcessInfo.processInfo returns the process-wide live object; the
        // BOOL getter is sent only when the object answers it.
        unsafe {
            let info = send_id(class(c"NSProcessInfo")?, c"processInfo")?;
            responds_to(info, c"isLowPowerModeEnabled")
                .then(|| msg_send!(info, c"isLowPowerModeEnabled"; -> bool))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_power_mode_maps_to_the_reported_setting() {
        assert_eq!(setting_name(false), "performance");
        assert_eq!(setting_name(true), "low-power");
    }

    #[test]
    fn this_mac_reports_its_low_power_mode_state() {
        let expected = low_power_mode().map(setting_name);
        assert!(expected.is_some(), "macOS 12 and later answer isLowPowerModeEnabled");
        assert_eq!(cpu_power_setting().as_deref(), expected);
    }
}
