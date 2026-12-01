//! CPU power setting for the CLI benchmarks. Not read on macOS yet (Low
//! Power Mode is a backlog follow-up), so the benchmarks print no setting.

pub fn cpu_power_setting() -> Option<String> {
    None
}
