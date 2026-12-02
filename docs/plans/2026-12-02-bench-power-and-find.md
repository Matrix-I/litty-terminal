# Bench power setting, live-find throughput and stress comment Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [x]`.

**Goal:** close backlog group C (`docs/plans/2026-11-26-full-test-fix-backlog.md`):
434 report the CPU power setting in the profile-sensitive JSON benches,
318 let `+bench-pty-throughput` run with the find box open, 441 fix the stale
`// SLAs:` comment, 438 close as not reproduced.
**Architecture:** additive fields in the existing one-line JSON reports; the
throughput GUI child gets an optional find query and opens the find box once
its window exists. No new module, no ADR.
**Tech Stack:** Rust, `crate::json::Json` for string escaping.
**Branch:** `feat/bench-power-and-find` (from `main` at cad2f32).

## Confirmed Requirements
- 434: only the benches measured as profile-sensitive get the setting:
  `+bench-input-latency`, `+bench-first-frame`, `+bench-scroll-fps`
  (investigation 2026-12-02: echo p50 1.9x, render p95 3–4x, first run
  1.3–2x under `balanced`). `+bench-dsr`, `+bench-pty-throughput`,
  `+bench-ram` stay as they are (no measurable difference).
- 434: the setting is a JSON field `"cpu_power":"<setting>"`, `null` when it
  cannot be read; not a text line (user choice).
- 318: `+bench-pty-throughput [MiB] [--find <query>]`; every kind runs with the
  find box open on that query; each JSON line gains `"find":"<query>"` or
  `"find":null`. Without `--find` the run is unchanged (user choice).
- 438: close as not reproduced on this host, recording the evidence; no
  warm-up code (user decision).
- Linux only for verification; macOS deferred (memory: Linux focus).

## Decision Log
- 434 JSON field, 318 `--find` flag, 438 closed → not posted: no ticket
  (backlog item); recorded in the PR description "Decisions" section,
  together with the default "empty or missing `--find` value = no find".

## Scope Map
Rule: a benchmark report that depends on the CPU power setting says which
setting it ran under; the PTY throughput bench can measure the live-find cost.
- `src/bench_input.rs` `report` (input latency line) → in (Task 2)
- `src/bench_startup.rs` `summary` (first-frame summary line) → in (Task 2);
  the per-run `{"run":…}` lines → out: the summary is the report, one field is enough
- `src/app/mod.rs` scroll header line (`"benchmark":"scroll_swapchain"`) → in (Task 2);
  per-scenario lines → out: same reason
- `+bench-dsr`, `+bench-pty-throughput`, `+bench-ram` → out: not profile-sensitive (investigation)
- `+bench-perf` / `+bench-stress` / `+bench-features` / `+bench-all` → none: already print the text note
- `src/bench_throughput.rs` parent + GUI child args → in (Task 3)
- `src/cli.rs` parse + HELP → in (Task 3)
- `src/main.rs` dispatch → in (Task 3)
- `src/app/gui_bench.rs` `GuiBench::Throughput`, `src/app/mod.rs` window hook,
  `src/app/native_activation_test.rs` → in (Task 3)
- `src/bench.rs` `// SLAs:` comment → in (Task 1)
- macOS run of the new code → out (follow-up: already deferred in the backlog Mac item)

## Impact Map
- `bench_input::RunInfo` gains `cpu_power: Option<String>` → callers
  `src/app/gui_bench.rs:212` (sets it from `platform::cpu_power_setting()`),
  test `report_summarizes_each_stage` → intended (Task 2, test).
- `bench_input::report` output gains a field → readers: none in repo (scratch
  `summary.py` reads by key) → intended, additive.
- `bench_startup::summary(runs)` → `summary(runs, cpu_power)` → callers
  `bench_startup::run`, tests `summary_reports_run_one_apart_from_the_rest`
  and `a_single_run_has_no_later_runs_summary` (`src/bench_startup.rs:253`)
  → intended (Task 2, tests).
- `cli::Command::BenchPtyThroughput { mib }` → `{ mib, find }`,
  `BenchPtyThroughputGui { kind, mib, out }` → `{ kind, mib, out, find }` →
  callers `src/main.rs`, cli tests → intended (Task 3, tests).
- `bench_throughput::run(mib)` → `run(mib, find)`; `run_kind`/`run_kind_in`
  gain `find` → only caller `src/main.rs` → intended.
- `app::run_throughput_gui(stream_child)` → `(stream_child, find)` → caller
  `src/main.rs` → intended.
- `gui_bench::GuiBench::Throughput` → `Throughput { find }` → matches in
  `src/app/gui_bench.rs` (`render_observed`), `src/app/mod.rs:340`,
  `src/app/native_activation_test.rs:27` → unchanged behavior with `find: None`.
- `BenchCatChild` shares the GUI flag parse branch → unchanged (ignores `find`).

## Existing Data & States
- Committed JSONL in `docs/validation/*.jsonl` lack the new fields → stay as
  is; historic records.
- `--find` given without a value or with an empty value → treated as no find,
  and the line says `"find":null`, so the run is never mislabeled (Task 3 test).

## Global Constraints
- Rules: `CLAUDE.md` (project), `~/.claude/CLAUDE.md` (global). Layering
  (`src/layering_tests.rs`): all touched modules are crate-root or `app`.
- No hot-path change: the setting is read once per report; the find box is
  opened once at window creation.
- Verification (project): `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`,
  `cargo test` (outside sandbox), `cargo clippy --all-targets -- -D warnings`,
  `git diff --check`.
- Commits: only when the user asks; Conventional Commits, scope `bench`.
  Each task ends at a `Ready to commit` checkpoint.

## Technical Defaults
- JSON string values via `crate::json::Json::Str(..).encode()` (escapes `"`,
  `\`, control chars) — existing helper.
- `--find` may appear anywhere after the command; MiB still parsed from
  `args[2]` (falls back to the default when `args[2]` is `--find`, like any
  non-number).
- The query uses the find box defaults (regex on, as `SearchBar::new`).
- The GUI child receives the query as an optional 5th argument.

## Risks & Rollback
- A consumer that rejects unknown JSON keys → none in repo; additive keys.
  Revert: drop the commit.
- Opening the find box before the pane prints anything → the live refresh
  re-runs on output (`refresh_search_on_output`); checked in the e2e step.
- macOS not compiled locally → CI builds it; reported as not verified.

### Task 1: Stress comment matches the checks; close 438
Type: docs · Files: `src/bench.rs:643-647`, `docs/plans/2026-11-26-full-test-fix-backlog.md:441-453`
RED: n/a — no executable behavior, checked by diff review against `src/bench.rs:648-652` and `cargo check`.

- [x] Replace the comment block at `src/bench.rs:643-647` with:
```rust
    // Limits (printed again in the evaluation below):
    // - Throughput >= STRESS_MIN_LINES_PER_SEC
    // - Worst stall <= 3.0 ms
    // - Post-stress probe <= 0.05 ms
    // - Scrollback lines >= 1,000
```
- [x] In the backlog, tick the 441 item (`- [x]`) and append ` Fixed on
  feat/bench-power-and-find.`; tick the 438 item and append: `Closed, not
  reproduced (2026-12-02, Linux, this host): under \`balanced\` APC and Sixel
  moved < 10% and the file read only with a compositor running; what moved
  is sustained (\`+bench-perf\` stall 1.9 → 2.8–3.0 ms, throughput −13%),
  and a 300 ms busy loop before the run changed nothing, so a warm-up would
  not help. An in-process warm-up was not tried.`
- [x] `cargo check` → ok.
- [x] Ready to commit: `src/bench.rs docs/plans/2026-11-26-full-test-fix-backlog.md` — `docs(bench): match the stress limits comment and close the warm-up item`

### Task 2: `cpu_power` field in the profile-sensitive JSON benches
Type: feature · Test level: unit (+ e2e in Task 4)
Files: `src/bench.rs` (near `cpu_power_note`, ~line 39; tests module),
`src/bench_input.rs:63-69, 90-108, 202-213`, `src/app/gui_bench.rs:212-217`,
`src/bench_startup.rs:126-146, 206, 243-249`, `src/app/mod.rs:365-366`
Interfaces: Produces `pub fn cpu_power_field(setting: Option<&str>) -> String`
and `pub fn cpu_power_json() -> String` in `crate::bench`;
`RunInfo { .., pub cpu_power: Option<String> }`;
`pub fn summary(runs: &[Stages], cpu_power: Option<&str>) -> String`.

- [x] RED: in `src/bench.rs` tests add
```rust
    #[test]
    fn cpu_power_field_names_the_setting_or_null() {
        assert_eq!(cpu_power_field(Some("balanced")), "\"cpu_power\":\"balanced\"");
        assert_eq!(cpu_power_field(None), "\"cpu_power\":null");
        assert_eq!(cpu_power_field(Some("a\"b")), "\"cpu_power\":\"a\\\"b\"");
    }
```
  In `src/bench_input.rs` test `report_summarizes_each_stage`, build `info`
  with `cpu_power: Some("balanced".into())` and add
  `assert!(json.contains("\"monitor_millihz\":120000,\"cpu_power\":\"balanced\","));`
  and a second report with `cpu_power: None` asserting
  `contains("\"cpu_power\":null")` and `Json::parse(..).is_ok()`.
  In `src/bench_startup.rs` test `summary_reports_run_one_apart_from_the_rest`,
  call `summary(&[run(500.0), run(10.0), run(30.0)], Some("performance"))` and add
  `assert!(json.contains("\"endpoint\":\"gpu_complete\",\"cpu_power\":\"performance\","));`
  (the test already parses the JSON at `:249`).
  In `a_single_run_has_no_later_runs_summary` (`src/bench_startup.rs:253-257`)
  call `summary(&[..], None)` and add
  `assert!(json.contains("\"cpu_power\":null,"), "{json}");`.
- [x] `cargo test bench` → FAIL to compile (`cpu_power_field`, `RunInfo.cpu_power`, `summary` arity missing). — deviated: RED not run separately (tests and code written together); see checkpoint 1
- [x] Implement in `src/bench.rs` after `print_cpu_power_note`:
```rust
/// `"cpu_power":<setting>` for the benchmarks that print one JSON line and
/// whose results move with the CPU power setting (backlog item 434); `null`
/// when the setting cannot be read.
pub fn cpu_power_field(setting: Option<&str>) -> String {
    let value = setting.map_or(crate::json::Json::Null, |s| crate::json::Json::Str(s.to_owned()));
    format!("\"cpu_power\":{}", value.encode())
}

pub fn cpu_power_json() -> String {
    cpu_power_field(crate::platform::cpu_power_setting().as_deref())
}
```
- [x] `src/bench_input.rs`: add to `RunInfo` the field
  `/// CPU power setting the run used (`None` when unreadable).` `pub cpu_power: Option<String>,`;
  in `report` change `\"monitor_millihz\":{},` to `\"monitor_millihz\":{},{},`
  and add the argument `crate::bench::cpu_power_field(info.cpu_power.as_deref()),`
  right after `info.monitor_millihz,`.
- [x] `src/app/gui_bench.rs:212`: add `cpu_power: crate::platform::cpu_power_setting(),` to the `RunInfo`.
- [x] `src/bench_startup.rs`: `pub fn summary(runs: &[Stages], cpu_power: Option<&str>) -> String`;
  final format becomes
  `"{{\"benchmark\":\"first_frame\",\"endpoint\":\"gpu_complete\",{},\"runs\":{},\"first_run\":{first},\"later_runs\":{later}}}"`
  with arguments `crate::bench::cpu_power_field(cpu_power), runs.len()`;
  line 206: `println!("{}", summary(&results, crate::platform::cpu_power_setting().as_deref()));`
- [x] `src/app/mod.rs:365`: change `\"monitor_millihz\":{},` to
  `\"monitor_millihz\":{},{},` and add `crate::bench::cpu_power_json(),` after `refresh.unwrap_or(0),`.
- [x] `cargo test bench` → PASS; `cargo clippy --all-targets -- -D warnings` → ok.
- [x] Ready to commit: `src/bench.rs src/bench_input.rs src/bench_startup.rs src/app/gui_bench.rs src/app/mod.rs` — `feat(bench): report the cpu power setting in the json benches`

### Task 3: `+bench-pty-throughput --find <query>`
Type: feature · Test level: unit (+ e2e in Task 4)
Files: `src/cli.rs:32-34, 42-44, 69, 129-142, 243-256`, `src/main.rs:119-131`,
`src/bench_throughput.rs:150-210` (+ tests), `src/app/mod.rs:340-347, 601-604`,
`src/app/gui_bench.rs:262-273`, `src/app/native_activation_test.rs:27`
Interfaces: `Command::BenchPtyThroughput { mib: usize, find: Option<String> }`,
`Command::BenchPtyThroughputGui { kind: String, mib: usize, out: String, find: Option<String> }`,
`fn find_arg(args: &[String], from: usize) -> Option<String>` (cli),
`pub fn run(mib: usize, find: Option<&str>) -> Result<(), String>`,
`fn report_line(kind: &str, bytes: u64, ns: u64, grid_only: f64, find: Option<&str>) -> String`,
`pub(crate) fn run_throughput_gui(stream_child: Vec<String>, find: Option<String>)`,
`GuiBench::Throughput { find: Option<String> }`.

- [x] RED: in `src/cli.rs` test `bench_pty_throughput_parses_size_and_internal_arguments`,
  update the existing asserts to `find: None` and add
```rust
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "8", "--find", "err"])), Command::BenchPtyThroughput { mib: 8, find: Some("err".into()) });
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "--find", "err"])), Command::BenchPtyThroughput { mib: 64, find: Some("err".into()) });
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "8", "--find"])), Command::BenchPtyThroughput { mib: 8, find: None });
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "8", "--find", ""])), Command::BenchPtyThroughput { mib: 8, find: None });
        assert_eq!(
            parse(&argv(&["+bench-pty-throughput-gui", "sgr", "8", "/tmp/r", "err"])),
            Command::BenchPtyThroughputGui { kind: "sgr".into(), mib: 8, out: "/tmp/r".into(), find: Some("err".into()) }
        );
```
  (the existing GUI assert gets `find: None`). In
  `help_lists_every_user_command_and_each_parses` (`src/cli.rs:272-280`) add
  `assert!(HELP.contains("[--find QUERY]"), "help misses --find");`. In `src/bench_throughput.rs` tests add
```rust
    #[test]
    fn report_line_names_the_find_query_or_null() {
        let with = report_line("ascii", 1024 * 1024, 1_000_000_000, 2.0, Some("err\"or"));
        let json = crate::json::Json::parse(&with).expect("valid JSON");
        assert_eq!(json.get("find").and_then(|v| v.as_str()), Some("err\"or"));
        assert_eq!(json.get("kind").and_then(|v| v.as_str()), Some("ascii"));
        assert!(with.contains("\"seconds\":1.000"));
        let without = report_line("ascii", 1024 * 1024, 1_000_000_000, 2.0, None);
        assert!(without.contains("\"kind\":\"ascii\",\"find\":null,"));
        assert!(crate::json::Json::parse(&without).is_ok());
    }
```
- [x] `cargo test -- cli:: bench_throughput` → FAIL to compile (fields, `report_line` missing).
- [x] `src/cli.rs`: add after `count_arg`
```rust
/// The value after `--find` among `args[from..]`: the query the throughput
/// benchmark keeps in the find box. `None` when absent or empty.
fn find_arg(args: &[String], from: usize) -> Option<String> {
    let i = args.iter().skip(from).position(|a| a == "--find")? + from;
    args.get(i + 1).filter(|q| !q.is_empty()).cloned()
}
```
  `BenchPtyThroughput { mib: .., find: find_arg(args, 2) }`; in the GUI/cat
  branch `let find = args.get(5).filter(|q| !q.is_empty()).cloned();` and
  `Command::BenchPtyThroughputGui { kind, mib, out, find }`; add `find` to both
  variants with doc `/// Query kept in the find box while the stream runs.`.
  HELP line 69 becomes two lines:
  `"  +bench-pty-throughput [MIB] [--find QUERY]\n",`
  `"                             Bytes per second through PTY, parser and drawing\n",`
- [x] `src/bench_throughput.rs`: `run_kind(exe, kind, mib, find: Option<&str>)`,
  `run_kind_in(exe, kind, mib, find, dir)`; spawn with
  `.args([GUI_FLAG, kind, &mib.to_string(), &out_str]).args(find)`; extract
```rust
/// One JSON report line for a stream kind.
fn report_line(kind: &str, bytes: u64, ns: u64, grid_only: f64, find: Option<&str>) -> String {
    let in_app = mb_per_s(bytes, ns);
    let find = find.map_or(crate::json::Json::Null, |q| crate::json::Json::Str(q.to_owned())).encode();
    format!(
        "{{\"benchmark\":\"pty_throughput\",\"kind\":\"{kind}\",\"find\":{find},\"mib\":{:.1},\"seconds\":{:.3},\"in_app_mb_s\":{in_app:.1},\"grid_only_mb_s\":{grid_only:.1},\"in_app_share_of_grid\":{:.3}}}",
        bytes as f64 / (1024.0 * 1024.0),
        ns as f64 / 1e9,
        if grid_only > 0.0 { in_app / grid_only } else { 0.0 },
    )
}
```
  and `run(mib, find)` prints `report_line(kind, bytes, ns, grid_only_mb_per_s(&data), find)`.
  Update the module doc: the optional query is passed as the GUI child's 5th
  argument and kept in the find box, so the in-app rate includes live find.
- [x] `src/main.rs`: `BenchPtyThroughput { mib, find } => bench_throughput::run(mib, find.as_deref())`;
  `BenchPtyThroughputGui { kind, mib, out, find } => … app::run_throughput_gui(vec![…], find)`;
  `BenchCatChild` unchanged.
- [x] `src/app/gui_bench.rs`: `Throughput { find: Option<String> }` (doc: "…; `find`
  is kept in the find box"); `render_observed` arm `Some(GuiBench::Throughput { .. })`.
- [x] `src/app/mod.rs`: `run_throughput_gui(stream_child, find)` →
  `GuiBench::Throughput { find }`; line 340 pattern `GuiBench::Throughput { .. }`;
  inside that block, before `s.window.request_redraw();`:
```rust
            if let Some(gui_bench::GuiBench::Throughput { find: Some(query) }) = &self.gui_bench {
                s.search.open();
                s.search.append_str(query);
                search_ui::refresh_search(s);
            }
```
  (if the borrow checker rejects `s` alongside `&self.gui_bench`, clone the
  query first: `let query = …clone();` before `let s = &mut self.windows[0];`).
- [x] `src/app/native_activation_test.rs:27`: `gui_bench::GuiBench::Throughput { find: None },`.
- [x] `cargo test -- cli:: bench_throughput` → PASS; `cargo clippy --all-targets -- -D warnings` → ok.
- [x] Ready to commit: `src/cli.rs src/main.rs src/bench_throughput.rs src/app/mod.rs src/app/gui_bench.rs src/app/native_activation_test.rs` — `feat(bench): run the pty throughput bench with the find box open`

### Task 4: Verification & Docs
Type: docs + verification

- [x] `docs/development/performance.md:186-196`: after "prints one JSON line."
  add "`+bench-input-latency`, `+bench-first-frame` and `+bench-scroll-fps`
  include `cpu_power`, the CPU power setting of the run as the OS reports
  it (on Linux the `energy_performance_preference` or governor string, e.g.
  `balance_performance`, `performance`; `null` when unreadable); their CPU-side stages are 2–4x slower under a balanced power profile than
  under `performance`."; the throughput row command becomes
  `litty +bench-pty-throughput [MiB] [--find QUERY]` and its Notes add
  "`--find` keeps the find box open on QUERY (regex) to measure live find;
  each line reports `find`".
- [x] README: no change — it lists no bench commands (`grep -n bench README.md`
  shows none of the JSON benches); state this in the PR.
- [x] Backlog: tick 434 (`- [x]`, append "Done for the three sensitive
  benches; dsr, pty-throughput and ram measured insensitive (2026-12-02).")
  and 318 (append "Done: `--find QUERY`.").
- [x] Full gate: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`;
  `cargo test` (outside sandbox); `cargo clippy --all-targets -- -D warnings`;
  `git diff --check` — quote results.
- [x] E2E (run by the orchestrator, checkpoint 2) (headless sway 1.11, gles2, release build, scratch `i434/run.sh`
  environment): `+bench-input-latency 200`, `+bench-first-frame 3`,
  `+bench-scroll-fps` each show `"cpu_power":"performance"` (or the current
  setting) and parse as JSON; `+bench-pty-throughput 8` lines show
  `"find":null`; `+bench-pty-throughput 8 --find 'needle'` lines show
  `"find":"needle"`, and a `wlshot` capture during a run shows the find box
  holding the query. Record in_app_mb_s with and without find.
- [x] Report not verified: macOS build/run (deferred); CI runs the unit tests
  (`ci.yml`), not the GUI e2e.
- [x] Ready to commit: `docs/development/performance.md docs/plans/2026-11-26-full-test-fix-backlog.md docs/plans/2026-12-02-bench-power-and-find.md` — `docs(bench): document cpu_power and the throughput find option`
