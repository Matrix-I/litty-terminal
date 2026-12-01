# Linux CLI Benchmark Limits (D8) Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** On Linux, the CLI benchmarks (`+bench-perf`, `+bench-stress`, `+bench-features`, `+bench-all`) use a stress throughput floor of 280,000 lines/s instead of 350,000, and print the CPU power setting they ran under, warning when it is not `performance` (ISSUE-015, decision D8).
**Architecture:** no ADR. A new platform function `platform::cpu_power_setting()` (Linux reads cpufreq sysfs; macOS is an explicit no-op) feeds a pure formatter in `src/bench.rs`; the throughput floor becomes a per-OS constant behind a pure check in `src/bench.rs`.
**Tech Stack:** Rust, std only (no new dependency).
**Branch:** `perf/linux-bench-limits` (backlog group 8 names `perf/<topic>`, `docs/plans/2026-11-26-full-test-fix-backlog.md` section 8; the project CLAUDE.md list does not include `perf/`, the backlog defines it).

## Confirmed Requirements

- D8, Linux part (user, 2026-12-01, option 1 of the ISSUE-015 investigation): the CLI benchmark limits assume the `performance` power profile; on Linux the stress throughput floor is **280,000 lines/s** (slowest measured `performance` run on the reference i5-8365U for the current build c3c5860: 297,153 lines/s in a 5-run interleaved `+bench-stress 100000` series, 322k–351k in the 3-profile series); every other limit is unchanged.
- The benchmark prints the CPU power setting it ran under and warns when it is not `performance` (user, same answer). "Profile" in the user's wording is shown as the raw cpufreq value the profile sets (`performance`, `balance_performance`, `power`), see Technical Defaults; `docs/development/performance.md` maps them to the profile names (Task 3).
- Linux only; macOS keeps 350,000 and reports no setting (user memory "Linux focus, macOS deferred").
- Evidence: investigation report `/tmp/claude-1000/-home-linh-nguyen-Desktop-litty-terminal/58f65f3f-40f0-4bfc-88c0-723d1e1a25da/scratchpad/d8/ISSUE-015-report.md`; its measurement table is copied into `docs/development/performance.md` by Task 3 so it survives the scratchpad.

## Decision Log

- D8 (Linux limits) → recorded in `docs/plans/2026-11-26-full-test-fix-backlog.md` Decisions by Task 3; no external ticket (the project tracks decisions in that file). PR description line: "D8: Linux CLI benches assume the `performance` power profile; stress throughput floor 280k lines/s on Linux (ISSUE-015 measurements)."

## Scope Map

Invariant: every Linux CLI benchmark run that checks the stress throughput limit uses the 280,000 floor and shows the CPU power setting it ran under.

- `+bench-stress [lines]` (`src/main.rs:90-94`) → in (Tasks 1, 2)
- `+bench-perf` (`src/main.rs:81-89`, runs the 20,000-line stress) → in (Tasks 1, 2)
- `+bench-all` (`src/main.rs:139-147`, same stress) → in (Tasks 1, 2)
- `+bench-features` (`src/main.rs:134-138`) → in (Task 2, note only; its limits all pass under `performance`)
- `scripts/pre-release-check.sh:151,168` runs `+bench-perf` / `+bench-features` and reads their exit code → in via the binary (covered by Impact Map)
- `scripts/pre-release-check.sh:245` writes `Throughput: ≥ 350,000 lines/sec` into the release report on every OS; the script runs on Linux too → in (Task 1, per-OS floor)
- `scripts/release-test-report.md:41` → out (generated output of the script above, regenerated at release; not hand-edited)
- Worst-stall ≤ 3 ms and every other limit → unchanged by D8 (user decision)
- `+bench-dsr`, `+bench-input-latency`, `+bench-first-frame`, `+bench-pty-throughput`, `+bench-scroll-fps`, `+bench-ram` → out (follow-up: show the power setting there too if their results prove profile-sensitive; outside ISSUE-015's failing limits)
- macOS Low Power Mode detection → out (follow-up in the backlog: macOS deferred)
- Single-pass benches without warm-up (64 KB / 1 MB read, APC, Sixel, stress stall; BiDi already takes the best of `BEST_OF_PASSES`, `src/bench.rs:493-499`) → out (follow-up: D8 option 2 was not chosen)
- Stale `// SLAs:` comment values at `src/bench.rs:607-611` other than the throughput line → out (follow-up: comment lists 20,000 lines/s / 25 ms / 1.0 ms / 10,000 lines, none of which the code checks)

## Impact Map

- `run_render_stress_benchmark(..).passed` (`src/bench.rs:617`) → `src/main.rs:84` (`+bench-perf`), `:91` (`+bench-stress`), `:142` (`+bench-all`) → before: Linux fails below 350,000 lines/s / after: Linux fails below 280,000 → intended (Task 1, `linux_stress_floor_is_280k`). macOS unchanged (Task 1, `macos_stress_floor_stays_350k`: compiled for macOS by `cargo clippy --all-targets --target aarch64-apple-darwin`, not run — no Mac).
- `scripts/pre-release-check.sh:151` (exit code of `+bench-perf`) → Linux passes between 280k and 350k where it failed before → intended (D8).
- Stress floor value → `scripts/pre-release-check.sh:245` report text → before: 350,000 on every OS / after: 280,000 on Linux, 350,000 elsewhere → intended (Task 1 Step 5, checked by running the script with `--perf`).
- Stdout of the four benchmark commands → gains one `CPU power setting: …` line before the first section when the setting is known → intended (Task 2 tests). Nothing parses that stdout (`grep -rn "bench-perf\|bench-stress\|bench-features" scripts .github` shows only exit-code use).
- `platform` API (`src/platform/mod.rs:24-35`) → new name `cpu_power_setting`; no existing caller changes.

## Existing Data & States

none: the change reads sysfs and prints; nothing is persisted. Machines without cpufreq (VMs, containers) → `None` → no line printed (Task 2, `an_empty_or_missing_cpufreq_reports_nothing`).

## Global Constraints

- Project rules: `CLAUDE.md` (layering: `bench.rs` is a crate-root module and may use `platform`; platform parity: same file and `pub fn` in `src/platform/linux/` and `src/platform/macos/`, exported by name from `src/platform/mod.rs`); global rules: `~/.claude/CLAUDE.md`.
- Verification (CLAUDE.md "Verification"): `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`, `cargo test` (outside the sandbox), `cargo clippy --all-targets -- -D warnings`, `git diff --check`. Also `cargo clippy --all-targets --target aarch64-apple-darwin -- -D warnings` (target installed; compiles the macOS code and its `#[cfg(test)]` tests, does not run them) for the macOS no-op and test; if it fails for a host-toolchain reason unrelated to this change (e.g. Objective-C build of `notifications.m`), report it as not run.
- No allocation concern: benchmark code is not a hot path.
- Commits: project says commit only when asked → checkpoints are `Ready to commit`, one logical change per commit, Conventional Commits `type(scope): summary`.

## Technical Defaults

- Linux setting source: `/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference` first (what power-profiles-daemon changes on intel_pstate / amd-pstate), else `scaling_governor` — the investigation showed the governor stays `powersave` across all three profiles on intel_pstate, so the governor alone would hide the cause. cpu0 only: the profile applies to all CPUs.
- "Full performance" = the value `performance` (both EPP and governor use that word).
- The note goes to stdout, one line, before the first benchmark section; a warning does not change the pass/fail verdict or exit code.
- The 280,000 threshold label is a literal string next to the constant (no number-formatting helper for one use).

## Risks & Rollback

- A slower Linux machine passes where 350k would have flagged it → accepted by D8; the note makes a non-`performance` run visible. Revert: the Task 1 commit restores 350k.
- Other Linux CPUs (AMD, older Intel without HWP) expose only `scaling_governor` → reported as the governor (Task 2 test). No risk to the app: the function is only called by the CLI benchmarks.
- No persisted data, API, or config format changes.

### Task 1: Linux stress throughput floor 280,000 lines/s

Type: feature · Test level: unit · Files: `src/bench.rs:15-17` (constants next to `BEST_OF_PASSES`), `src/bench.rs:607-621` (verdict and its two output lines), end of `src/bench.rs` (new `mod tests`), `scripts/pre-release-check.sh:203-204,245` (report text).
Interfaces: Produces `fn stress_throughput_ok(lines_per_sec: f64) -> bool`, `const STRESS_MIN_LINES_PER_SEC: f64`, `const STRESS_MIN_LABEL: &str` (private to `bench.rs`).

- [x] Step 1 — write the failing tests: append to `src/bench.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    /// D8: the slowest `performance`-profile run of c3c5860 on the
    /// reference i5-8365U (297,153 lines/s) passes; the floor itself passes.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_stress_floor_is_280k() {
        assert!(stress_throughput_ok(297_153.0));
        assert!(stress_throughput_ok(280_000.0));
        assert!(!stress_throughput_ok(279_999.0));
        assert_eq!(STRESS_MIN_LABEL, "280,000");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_stress_floor_stays_350k() {
        assert!(stress_throughput_ok(350_000.0));
        assert!(!stress_throughput_ok(349_999.0));
        assert_eq!(STRESS_MIN_LABEL, "350,000");
    }
}
```

- [x] Step 2 — add the check with today's floor on every OS, so the test fails for the right reason. After `const BEST_OF_PASSES: usize = 10;` add:

```rust
const STRESS_MIN_LINES_PER_SEC: f64 = 350_000.0;
const STRESS_MIN_LABEL: &str = "350,000";

fn stress_throughput_ok(lines_per_sec: f64) -> bool {
    lines_per_sec >= STRESS_MIN_LINES_PER_SEC
}
```

Run `cargo test --bin litty bench::tests` → expect FAIL: `linux_stress_floor_is_280k` panics on `assert!(stress_throughput_ok(297_153.0))`.

- [x] Step 3 — make the floor per OS. Replace the two constants from Step 2 with:

```rust
/// Stress throughput floor. 350,000 lines/s was set on an Apple M1 Pro
/// (610,940 lines/s, docs/development/performance.md); an i5-8365U on the
/// `performance` power profile gives 297k–351k, so Linux uses 280,000
/// (ISSUE-015, decision D8).
#[cfg(target_os = "linux")]
const STRESS_MIN_LINES_PER_SEC: f64 = 280_000.0;
#[cfg(target_os = "linux")]
const STRESS_MIN_LABEL: &str = "280,000";
#[cfg(not(target_os = "linux"))]
const STRESS_MIN_LINES_PER_SEC: f64 = 350_000.0;
#[cfg(not(target_os = "linux"))]
const STRESS_MIN_LABEL: &str = "350,000";
```

In `run_render_stress_benchmark`: change the comment line `// - Throughput >= 20,000 lines/sec` to `// - Throughput >= STRESS_MIN_LINES_PER_SEC`; change `let pass_throughput = throughput_lines_s >= 350_000.0;` to `let pass_throughput = stress_throughput_ok(throughput_lines_s);`; change the output line to:

```rust
    println!("  • Throughput        >= {STRESS_MIN_LABEL} lines/s : {}", if pass_throughput { format!("{green}PASS ({:.0} lines/s){reset}", throughput_lines_s) } else { format!("{red}FAIL ({:.0} < {STRESS_MIN_LABEL}){reset}", throughput_lines_s) });
```

Run `cargo test --bin litty bench::tests` → expect PASS. Run `grep -n "350_000\|350,000" src/bench.rs` → only the `not(target_os = "linux")` constants and the macOS test remain.

- [x] Step 4 — `cargo clippy --all-targets --target aarch64-apple-darwin -- -D warnings` (macOS constants and `macos_stress_floor_stays_350k` compile; the test is not run) or record why it could not run. — deviated: not run, host build.rs panics and cc rejects `-arch`; macOS follow-up in the backlog
- [x] Step 5 — release report text. In `scripts/pre-release-check.sh`, directly before `cat <<EOF > "$REPORT_FILE"` (line 204) add:

```bash
# Mirrors STRESS_MIN_LINES_PER_SEC in src/bench.rs (decision D8).
if [[ "$(uname -s)" == "Linux" ]]; then STRESS_FLOOR="280,000"; else STRESS_FLOOR="350,000"; fi
```

and change line 245 `- **Throughput**: $\ge$ 350,000 lines/sec.` to `- **Throughput**: $\ge$ $STRESS_FLOOR lines/sec.` Check: `bash -n scripts/pre-release-check.sh`; `cargo build --release`; `scripts/pre-release-check.sh --perf` (it rewrites `scripts/release-test-report.md`); `grep -n "Throughput" scripts/release-test-report.md` → expect `- **Throughput**: $\ge$ 280,000 lines/sec.`; then, after `git status --short scripts/release-test-report.md` shows only this run's change, `git checkout -- scripts/release-test-report.md` so the generated sample stays unchanged. — deviated: the report file is gitignored (`.gitignore:9`), nothing to restore; the `--perf` run itself failed its perf limits, the report line read `280,000` `--perf` may also build and run tests first (long run). Report the non-Linux `350,000` branch as checked by reading only.
- [x] Step 6 — Ready to commit: `src/bench.rs scripts/pre-release-check.sh` — "perf(bench): use a 280k lines/s stress floor on linux"

### Task 2: report the CPU power setting before the CLI benchmarks

Type: feature · Test level: unit (Linux sysfs reader against real temp files; pure formatter) · Files: new `src/platform/linux/power.rs`, new `src/platform/macos/power.rs`, `src/platform/linux/mod.rs:19-20`, `src/platform/macos/mod.rs` (next to `pub use filesystem::exchange_directories;`, line 20), `src/platform/mod.rs:24-35` (export list), `src/bench.rs` (formatter + printer + tests), `src/main.rs:81-94,134-147` (calls).
Interfaces: Produces `pub fn cpu_power_setting() -> Option<String>` (both platforms, exported as `platform::cpu_power_setting`); `fn read_cpu_power_setting(cpufreq: &Path) -> Option<String>` (Linux, private); `fn cpu_power_note(setting: Option<&str>) -> Option<String>` and `pub fn print_cpu_power_note()` in `bench.rs`.

- [x] Step 1 — failing tests for the Linux reader. Create `src/platform/linux/power.rs` with the tests and a stub that reads nothing:

```rust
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

fn read_cpu_power_setting(_cpufreq: &Path) -> Option<String> {
    None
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
```

In `src/platform/linux/mod.rs` after `pub use filesystem::exchange_directories;` add:

```rust
mod power;
pub use power::cpu_power_setting;
```

Run `cargo test --bin litty platform::linux::power` → expect FAIL: the first three tests get `None`.

- [x] Step 2 — implement the reader. Replace the stub `read_cpu_power_setting` with:

```rust
fn read_cpu_power_setting(cpufreq: &Path) -> Option<String> {
    ["energy_performance_preference", "scaling_governor"].iter().find_map(|name| {
        let value = std::fs::read_to_string(cpufreq.join(name)).ok()?;
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    })
}
```

Run `cargo test --bin litty platform::linux::power` → expect PASS (4 tests).

- [x] Step 3 — macOS twin and export. Create `src/platform/macos/power.rs`:

```rust
//! CPU power setting for the CLI benchmarks. Not read on macOS yet (Low
//! Power Mode is a backlog follow-up), so the benchmarks print no setting.

pub fn cpu_power_setting() -> Option<String> {
    None
}
```

In `src/platform/macos/mod.rs` after `pub use filesystem::exchange_directories;` add `mod power;` and `pub use power::cpu_power_setting;`. In `src/platform/mod.rs`, add `cpu_power_setting,` to the `pub(crate) use imp::{ … }` list after `confirm, install_menu,` (line 31) so the line reads `confirm, cpu_power_setting, install_menu,`.

- [x] Step 4 — failing tests for the note. Append inside `mod tests` in `src/bench.rs`:

```rust
    #[test]
    fn the_performance_setting_is_shown_without_a_warning() {
        assert_eq!(cpu_power_note(Some("performance")).as_deref(), Some("CPU power setting: performance"));
    }

    #[test]
    fn any_other_setting_is_shown_with_a_warning() {
        for setting in ["balance_performance", "power", "powersave"] {
            let note = cpu_power_note(Some(setting)).unwrap();
            assert_eq!(
                note,
                format!("CPU power setting: {setting} (WARNING: the limits assume 'performance', for example `powerprofilesctl set performance`)")
            );
        }
    }

    #[test]
    fn an_unknown_setting_prints_nothing() {
        assert_eq!(cpu_power_note(None), None);
    }
```

Add a stub after `stress_throughput_ok`:

```rust
fn cpu_power_note(_setting: Option<&str>) -> Option<String> {
    None
}
```

Run `cargo test --bin litty bench::tests` → expect FAIL: the first two new tests (got `None`).

- [x] Step 5 — implement the note and the printer. Replace the stub with:

```rust
/// The line the CLI benchmarks print before their first section: the CPU
/// power setting they ran under, with a warning when it is not
/// `performance`, which their limits assume (ISSUE-015, decision D8). The
/// warning does not change the verdict.
fn cpu_power_note(setting: Option<&str>) -> Option<String> {
    let setting = setting?;
    Some(if setting == "performance" {
        format!("CPU power setting: {setting}")
    } else {
        format!("CPU power setting: {setting} (WARNING: the limits assume 'performance', for example `powerprofilesctl set performance`)")
    })
}

pub fn print_cpu_power_note() {
    if let Some(note) = cpu_power_note(crate::platform::cpu_power_setting().as_deref()) {
        println!("{note}");
    }
}
```

In `src/main.rs`, add `bench::print_cpu_power_note();` as the first statement of the `cli::Command::BenchPerf` arm, of the `cli::Command::BenchStress { lines }` arm, of the `cli::Command::BenchFeatures` arm, and inside `if bench_all {` before `bench::run_latency_benchmark()`.

Run `cargo test --bin litty bench::tests` → expect PASS (5 tests on Linux).

- [x] Step 6 — `cargo clippy --all-targets --target aarch64-apple-darwin -- -D warnings` or record why it could not run. — deviated: not run, same host toolchain failure
- [x] Step 7 — Ready to commit: `src/platform/linux/power.rs src/platform/linux/mod.rs src/platform/macos/power.rs src/platform/macos/mod.rs src/platform/mod.rs src/bench.rs src/main.rs` — "feat(bench): print the cpu power setting before the cli benchmarks"

### Task 3: Verification & Docs

Type: docs + verification · Files: `docs/development/performance.md` (Linux section, after the Linux table), `docs/plans/2026-11-26-full-test-fix-backlog.md` (D8 entry, ISSUE-015 entry, Progress row 8, macOS follow-up), `docs/validation/2026-11-23-full-test-issues.md` (ISSUE-015 Status line, after its Notes).

- [x] Step 1 — full verification, quoting each result: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo clippy --all-targets --target aarch64-apple-darwin -- -D warnings` (compiles, does not run, the macOS test; or why not); `cargo test` (outside the sandbox); `cargo clippy --all-targets -- -D warnings`; `git diff --check`. — deviated: macOS clippy not run (host toolchain); the rest clean, `cargo test` 970 + 1 + 17 passed
- [x] Step 2 — end to end on the Linux host (release build `cargo build --release`). Record the current profile with `powerprofilesctl get` and restore it at the end. (a) `powerprofilesctl set performance`, run `target/release/litty +bench-stress 100000` 3 times: expect the first output line `CPU power setting: performance`, the line `Throughput        >= 280,000 lines/s`, and exit 0 when throughput ≥ 280k and the other limits pass (investigation: 297k–351k). (b) `powerprofilesctl set balanced`, run `target/release/litty +bench-perf` once: expect `CPU power setting: balance_performance (WARNING: …)`. (c) `target/release/litty +bench-features` once: expect the note line. Quote the lines and exit codes. If `powerprofilesctl` is missing or refuses, report (a)–(b) as not run and show the note with whatever setting the host has. — deviated: (a) throughput PASS at 331,837 / 343,993 / 350,449, exits 1/0/0 (run 1 failed the unchanged stall limit, 3.78 ms); (b) the host was on battery, so `balanced` printed `balance_power (WARNING: …)`; profile restored to `performance`
- [x] Step 3 — `docs/development/performance.md`, Linux section: add a subsection `### CLI benchmark limits (D8)` stating: the CLI benchmarks assume the `performance` power profile and print the setting they ran under; Linux uses a 280,000 lines/s stress floor (other limits as on macOS), chosen below the slowest `performance` run of c3c5860 (297,153 lines/s, 5 interleaved `+bench-stress 100000` runs); the printed setting is the cpufreq value each GNOME power profile sets (`performance` → `performance`, `balanced` → `balance_performance`, `power-saver` → `power`, as measured); then the measurement table from the investigation report (Evidence table: the `performance`, `balanced`, `power-saver` columns, build c3c5860, 2026-12-01, i5-8365U, on AC, 3 runs each) and one sentence that the cpufreq governor stayed `powersave` in all three (intel_pstate), so the profile, not the governor, is what matters.
- [x] Step 4 — backlog `docs/plans/2026-11-26-full-test-fix-backlog.md`: keep D8 unticked (its macOS ProMotion part stays open) and replace the 2026-12-01 "measure first" line under it with `Linux answer: Linux benches assume the performance profile and print the setting; stress floor 280,000 lines/s on Linux, other limits unchanged (2026-12-01). macOS part deferred.`; tick ISSUE-015 with `(perf/linux-bench-limits)`; Progress row 8 → `2 (ISSUE-016 not reproduced; ISSUE-015 perf/linux-bench-limits)`; add under group 8 the follow-ups from this plan's Scope Map (macOS Low Power Mode note; power note for the other benches; warm-up for single-pass benches; stale `// SLAs:` comment in `src/bench.rs`).
- [x] Step 5 — issue note: add to ISSUE-015 `- Status: fixed on perf/linux-bench-limits (<commit ids>), decision D8: the misses follow the power profile (power-saver fails every CPU-bound limit 2–5x, balanced misses throughput and single-shot benches, performance passes all but throughput at 322k–351k); Linux floor 280,000 lines/s, benches print the CPU power setting. Measured 2026-12-01 on the i5-8365U, see docs/development/performance.md.` — deviated: no commit ids (no commits during execution); the line also names the unverified macOS build
- [x] Step 6 — `git diff --check`; Ready to commit: the three docs files — "docs: record d8 and the linux bench limits" (lowercase per project format).
- [x] Step 7 — final gate (global `CLAUDE.md` "Before reporting done"), including `code-review-strict`. CI note: CI runs `cargo test` but no benchmark; the PR must quote the Step 2 local run.
