# Test tooling follow-ups Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [x]`.

**Goal:** close the five open test-tooling follow-ups of
`docs/plans/2026-11-26-full-test-fix-backlog.md` (xdg-open smoke skip, test
shell `$ENV`, CI never runs the xdg-open smoke, `ShellScript` on a `noexec`
`/tmp`, ISSUE-025 X11 test skipped in CI).
**Architecture:** test-only helpers and CI steps; no production code changes.
**Tech Stack:** Rust tests, GitHub Actions (`.github/workflows/ci.yml`).
**Branch:** `fix/test-tooling-followups` (from `main` 54d31d7).

## Confirmed Requirements
- xdg-open smoke: `LITTY_XDG_OPEN_SMOKE` unset → skip with a message that
  says "not set"; set to anything other than `1` → panic (misconfiguration);
  `1` → run. libtest has no skip state, so a skip still shows `ok`; the doc
  comment says so (user choice).
- CI: add only the xdg-open smoke (install `xdg-utils`) and the ISSUE-025 X11
  test to the Linux job; the Python smokes and a full `cargo test` under Xvfb
  stay out (user choice).
- Linux only; macOS deferred.

## Decision Log
- Both choices above → not posted: no ticket (backlog items); recorded in the
  PR "Decisions" section.

## Scope Map
Rule: a test-tooling check either runs for real or says plainly why it did not,
and CI runs the Linux checks it can run.
- `src/platform/process.rs` `linux_xdg_open_dispatch_smoke` gate → in (Task 3)
- `src/terminal/pty.rs` `spawn_test_shell` (`$ENV`) → in (Task 2)
- `src/terminal/pty.rs` `ShellScript::new` (`/tmp`) → in (Task 1)
- other test fixtures that exec from the temp dir → out (follow-up added to
  the backlog in Task 5; outside the listed items): `src/security_poc.rs:225-235`
  (`hung_helper.sh`, `poc_cwe400_hung_paste_helpers_are_killed_and_bounded`
  fails on a `noexec` `/tmp`) and the stub `$BROWSER` in
  `src/platform/process.rs:252-262` (opt-in smoke only)
- other test shells that read `$ENV` → out (follow-up added in Task 5): the
  login-shell fallbacks in `shell_exec_fallback` (`pty.rs:1624`) and the
  `Pty::spawn_in` tests (`pty.rs:1450, 1461, 1752`) start an interactive login
  shell on purpose; the `sh -c` helpers are non-interactive and ignore `$ENV`
- `src/platform/linux/native/x11.rs` `hidden_test_window_with` skip →
  in (Task 4): under `LITTY_REQUIRE_X11` a skip fails, as `skip_x11_test` does
  in `src/render/renderer/tests.rs:261`
- `.github/workflows/ci.yml` Linux job → in (Task 4)
- `scripts/linux/run.sh` Python smokes in CI → out (user choice)
- full `cargo test` under Xvfb in CI → out (user choice; lavapipe failures per the CI comment)

## Impact Map
- `hidden_test_window_with` (14 call lines in `x11.rs` tests via
  `hidden_test_window` / `_builtin_im`) → before: skip silently; after: same,
  unless `LITTY_REQUIRE_X11` is set, then panic → intended (Task 4). Only the
  CI Xvfb step sets it, and it runs only the tests it lists with `--exact`.
- `spawn_test_shell` callers (`pty.rs` tests) → the shell now gets `ENV=` →
  intended: a POSIX `sh` skips an empty `$ENV` (Task 2 test).
- `ShellScript::new` callers (`pty.rs` exec-fallback tests) → the script moves
  from `/tmp` to the test binary's directory → intended (Task 1 test).
- `linux_xdg_open_dispatch_smoke` → `run.sh` sets `1` → unchanged there.

## Existing Data & States
- A host with `LITTY_XDG_OPEN_SMOKE=0` (or `true`) exported → the smoke now
  panics when run with `--ignored` → intended (Task 3 test).
- Leftover `/tmp/litty-shell-*` files from older runs → untouched; harmless.

## Global Constraints
- Rules: `CLAUDE.md` (project), `~/.claude/CLAUDE.md` (global). Layering
  (`src/layering_tests.rs`): `platform` imports nothing from `render`, so
  Task 4 does not reuse `skip_x11_test`.
- No production behavior change; every edit is under `#[cfg(test)]` or in CI.
- Tests must not mutate the process environment (parallel tests).
- Verification (project): `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`,
  `cargo test` (outside sandbox), `cargo clippy --all-targets -- -D warnings`,
  `git diff --check`.
- Commits: only when the user asks; Conventional Commits, scopes `pty`,
  `linux`, `ci`. Each task ends at a `Ready to commit` checkpoint.

## Technical Defaults
- `ShellScript` lives next to the test binary (`std::env::current_exe()`
  parent, `target/<profile>/deps`): the kernel already executes from there, so
  it cannot be `noexec`. `CARGO_TARGET_TMPDIR`, which the backlog item
  suggests, is set only for integration tests and benches, not for unit
  tests in `src/`.
- `$ENV` is neutralized by passing `ENV=` (empty): POSIX `sh` reads `$ENV`
  only when it expands to a non-empty name.
- Env-dependent decisions are pure functions taking the variable's value, so
  tests need no `set_var`.

## Risks & Rollback
- The ubuntu runner's `xdg-open` may dispatch differently from the test
  image → the PR's CI run is the check; if it fails for environment reasons,
  drop the CI step and report it. Revert: drop the commit.
- `current_exe()` directory not writable (read-only target dir) → the fixture
  panics with the path; same failure class as today's `/tmp` write.

### Task 1: `ShellScript` fixture next to the test binary
Type: feature (test tooling) · Test level: unit
Files: `src/terminal/pty.rs:1601-1612` (+ new test in the same tests module)
Interfaces: Produces `ShellScript::new(name, body)` with the path
`<current_exe dir>/litty-shell-<name>-<pid>`.

- [x] RED: add in the `pty.rs` tests module, after the `ShellScript` impls:
```rust
    #[test]
    fn shell_script_fixture_lives_next_to_the_test_binary() {
        let script = ShellScript::new("location", "#!/bin/sh\nexit 0\n");
        let exe_dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        assert_eq!(script.0.parent(), Some(exe_dir.as_path()), "a noexec /tmp must not matter: {}", script.path());
        assert!(is_executable_file(script.path()));
    }
```
- [x] `cargo test --bin litty shell_script_fixture_lives_next_to_the_test_binary` → FAIL (`parent` is `/tmp`).
- [x] In `ShellScript::new` replace the `/tmp` path with:
```rust
            // Next to the test binary: the kernel already executes from there,
            // so a `noexec` `/tmp` cannot fail the exec-fallback preconditions.
            let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
            let path = dir.join(format!("litty-shell-{name}-{}", std::process::id()));
```
- [x] `cargo test --bin litty -- terminal::pty::tests` → PASS.
- [x] Gate before the checkpoint: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo test` (outside sandbox); `cargo clippy --all-targets -- -D warnings`; `git diff --check` → clean.
- [x] Ready to commit: `src/terminal/pty.rs` — `test(pty): keep the shell script fixture out of /tmp`

### Task 2: test shell ignores the host `$ENV`
Type: feature (test tooling) · Test level: unit (real PTY)
Files: `src/terminal/pty.rs:1684-1689` (+ new test)
Interfaces: Produces `spawn_test_shell()` passing `[("ENV", "")]`.

- [x] RED: add after `spawn_test_shell`:
```rust
    #[test]
    fn test_shell_gets_an_empty_env_so_no_startup_file_runs() {
        let pty = spawn_test_shell();
        let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
        let screen = |g: &Grid| -> String {
            let row = |r: usize| -> String { g.display_row(r).iter().map(|c| char::from_u32(c.codepoint).filter(|&c| c != '\0').unwrap_or(' ')).collect() };
            (0..24).map(|r| row(r).trim_end().to_string()).collect::<Vec<_>>().join("\n")
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let notify_grid = grid.clone();
        pty.spawn_reader(grid, move || {
            let _ = tx.send(screen(&notify_grid.lock()));
        }, || {})
        .expect("spawn reader");
        // `%s` keeps the marker out of the echoed command line.
        pty.write(b"printf 'env%s=[%s]\\n' '' \"${ENV-unset}\"\r").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut last = String::new();
        while let Ok(text) = rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            let done = text.contains("env=[");
            last = text;
            if done {
                break;
            }
        }
        assert!(last.contains("env=[]"), "the test shell must get ENV set and empty:\n{last}");
    }
```
- [x] `cargo test --bin litty test_shell_gets_an_empty_env_so_no_startup_file_runs` → FAIL (`env=[unset]` on a host without `ENV`).
- [x] `spawn_test_shell` becomes
  `Pty::spawn_program("/bin/sh", &["sh"], &[("ENV", "")], (80, 24), (8, 16)).expect("spawn /bin/sh")`
  and its doc comment: "…which reads only `$ENV`; `ENV` is passed empty, so a
  host `ENV` never runs a startup file, and tests that type into it do not
  depend on `$SHELL`, `HOME` or `ENV` (ISSUE-012)."
- [x] `cargo test --bin litty -- terminal::pty::tests` → PASS.
- [x] Gate before the checkpoint: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo test` (outside sandbox); `cargo clippy --all-targets -- -D warnings`; `git diff --check` → clean.
- [x] Ready to commit: `src/terminal/pty.rs` — `test(pty): pass an empty ENV to the test shell`

### Task 3: xdg-open smoke says why it skipped
Type: feature (test tooling) · Test level: unit
Files: `src/platform/process.rs:238-251` (+ tests in the same module)
Interfaces: Produces `fn xdg_open_smoke_enabled(value: Option<&std::ffi::OsStr>) -> Result<bool, String>` (in `mod tests`, `#[cfg(target_os = "linux")]`).

- [x] RED: add in `src/platform/process.rs` `mod tests`:
```rust
    #[test]
    #[cfg(target_os = "linux")]
    fn xdg_open_smoke_runs_only_on_1_and_rejects_other_values() {
        use std::ffi::OsStr;
        assert_eq!(xdg_open_smoke_enabled(None), Ok(false));
        assert_eq!(xdg_open_smoke_enabled(Some(OsStr::new("1"))), Ok(true));
        let err = xdg_open_smoke_enabled(Some(OsStr::new("true"))).unwrap_err();
        assert!(err.contains("LITTY_XDG_OPEN_SMOKE=\"true\"") && err.contains("must be 1"), "{err}");
        assert!(xdg_open_smoke_enabled(Some(OsStr::new(""))).is_err());
    }
```
- [x] `cargo test --bin litty xdg_open_smoke_runs_only_on_1` → FAIL to compile (helper missing).
- [x] Add before the smoke test:
```rust
    /// Whether the xdg-open smoke runs: `None` (unset) skips, `1` runs, and
    /// any other value is a misconfiguration the run must not pass over.
    #[cfg(target_os = "linux")]
    fn xdg_open_smoke_enabled(value: Option<&std::ffi::OsStr>) -> Result<bool, String> {
        match value {
            None => Ok(false),
            Some(v) if v == "1" => Ok(true),
            Some(v) => Err(format!("LITTY_XDG_OPEN_SMOKE={:?} must be 1 (or unset to skip)", v.to_string_lossy())),
        }
    }
```
  Replace the gate at the start of `linux_xdg_open_dispatch_smoke` with:
```rust
        match xdg_open_smoke_enabled(std::env::var_os("LITTY_XDG_OPEN_SMOKE").as_deref()) {
            Ok(true) => {}
            Ok(false) => {
                eprintln!("LITTY_XDG_OPEN_SMOKE not set; skipping (it opens real apps on a desktop session)");
                return;
            }
            Err(e) => panic!("{e}"),
        }
```
  and add to its doc comment: "A skip still reports `ok` (libtest has no
  skipped state); look for the skip line with `--nocapture`."
  In the test's `unsafe` env block, after `set_var("BROWSER", …)`, add
  `std::env::set_var("MAILCAPS", "/dev/null");` with the comment
  "// xdg-open tries `run-mailcap` before `$BROWSER` (generic mode); an empty
  mailcap list makes it fall through, where mailcap is installed." (Mitigation
  for hosts with `run-mailcap`; its effect is verified only if the CI runner
  has `run-mailcap`, which the CI step prints.)
- [x] `cargo test --bin litty -- platform::process::tests` → PASS.
- [x] Gate before the checkpoint: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo test` (outside sandbox); `cargo clippy --all-targets -- -D warnings`; `git diff --check` → clean.
- [x] Ready to commit: `src/platform/process.rs` — `test(linux): make the xdg-open smoke reject a wrong setting`

### Task 4: CI runs the xdg-open smoke and the ISSUE-025 X11 test
Type: feature (test tooling + CI) · Test level: unit + CI run
Files: `src/platform/linux/native/x11.rs:1514-1531` (+ test in `mod tests`), `.github/workflows/ci.yml` (Linux steps after "X11 swapchain tests")
Interfaces: Produces `fn x11_skip(require: Option<&std::ffi::OsStr>, reason: &str)` in x11 `mod tests`.

- [x] RED: add in `x11.rs` `mod tests`:
```rust
    #[test]
    fn x11_skip_fails_when_ci_requires_x11() {
        x11_skip(None, "no X display");
        let required = std::panic::catch_unwind(|| x11_skip(Some(std::ffi::OsStr::new("1")), "no X display"));
        let message = required.expect_err("a required X11 test must not skip");
        let text = message.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(text.contains("LITTY_REQUIRE_X11 is set, but no X display"), "{text}");
    }
```
- [x] `cargo test --bin litty x11_skip_fails_when_ci_requires_x11` → FAIL to compile (helper missing).
- [x] Add in `mod tests` and use it in `hidden_test_window_with`:
```rust
    /// Skip an X11 test, unless CI requires X11 (`LITTY_REQUIRE_X11`, set by
    /// its Xvfb step), where a skip would pass unnoticed. Mirrors
    /// `skip_x11_test` in `render/renderer/tests.rs` (layering keeps them apart).
    fn x11_skip(require: Option<&std::ffi::OsStr>, reason: &str) {
        assert!(require.is_none(), "LITTY_REQUIRE_X11 is set, but {reason}");
        eprintln!("{reason}; skipping");
    }
```
  In `hidden_test_window_with`: the `DISPLAY` branch becomes
  `x11_skip(std::env::var_os("LITTY_REQUIRE_X11").as_deref(), "no X display"); return None;`
  and the `win.is_none()` branch becomes
  `x11_skip(std::env::var_os("LITTY_REQUIRE_X11").as_deref(), "X display unavailable");`.
- [x] `cargo test --bin litty -- platform::linux::native::x11::tests` → PASS.
- [x] `.github/workflows/ci.yml`: append to the X11 step's test list
  `platform::linux::native::x11::tests::root_position_follows_a_move_the_app_did_not_make`
  (before `--exact`), and add after that step:
```yaml
      - name: xdg-open dispatch smoke
        if: runner.os == 'Linux'
        # Drives open_target through the real xdg-open with a stub $BROWSER
        # (scripts/linux/run.sh runs it in the test image too).
        env:
          LITTY_XDG_OPEN_SMOKE: "1"
        run: |
          sudo apt-get install -y --no-install-recommends xdg-utils
          command -v run-mailcap || echo "run-mailcap: not installed"
          cargo test --bin litty -- platform::process::tests::linux_xdg_open_dispatch_smoke --exact --ignored --nocapture
```
- [x] Local CI check: `LITTY_REQUIRE_X11=1 xvfb-run -a -s "-screen 0 1280x800x24" cargo test --bin litty -- <the three X11 step tests> --exact` → 3 passed.
  The xdg-open smoke is NOT run on the host desktop (it can open real apps):
  build with `cargo test --bin litty --no-run`, then run the printed test
  binary under a clean environment:
  `env -i PATH=/usr/bin:/bin HOME=<fresh tmp dir> LITTY_XDG_OPEN_SMOKE=1 <test binary> platform::process::tests::linux_xdg_open_dispatch_smoke --exact --ignored --nocapture` → 1 passed.
- [x] Gate before the checkpoint: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo test` (outside sandbox); `cargo clippy --all-targets -- -D warnings`; `git diff --check` → clean.
- [x] Ready to commit, two commits: `src/platform/linux/native/x11.rs` — `test(linux): fail a skipped x11 test when ci requires x11`; `.github/workflows/ci.yml` — `build(ci): run the xdg-open smoke and the x11 position test on linux`

### Task 5: Verification & Docs
Type: docs + verification

- [x] Backlog `docs/plans/2026-11-26-full-test-fix-backlog.md`: tick the five
  items (xdg-open smoke skip text, Task 3 PTY helper `$ENV`, CI never runs
  `scripts/linux/run.sh`, `ShellScript` `/tmp`, ISSUE-025 test not in the Xvfb
  step), each with " Done on fix/test-tooling-followups."; the CI item adds
  "(xdg-open smoke only; the Python smokes, the other X11 tests and a full
  Xvfb run stay out)". Tick the CI item only if the CI smoke step stays in
  (PR run green). Add two open follow-ups after the `ShellScript` item:
  `hung_helper.sh` in `src/security_poc.rs` execs from the temp dir (fails on
  a `noexec` `/tmp`); the login-shell tests in `src/terminal/pty.rs`
  (`shell_exec_fallback`, `Pty::spawn_in` tests) still read a host `$ENV`.
- [x] `scripts/linux/README.md`: no change unless it describes the smoke's
  skip behavior (`grep -n XDG_OPEN scripts/linux/README.md`); README.md: no
  user-visible change.
- [x] Full gate: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`;
  `cargo test` (outside sandbox); `cargo clippy --all-targets -- -D warnings`;
  `git diff --check` — quote results.
- [x] E2E (local part done: Xvfb 3 passed, smoke under env -i passed; PR CI of #120 passed on both systems, with the new steps and the `run-mailcap` line in its log): the two local CI commands from Task 4 (smoke under `env -i`), and
  the PR's CI run (ubuntu + macOS) green, with the new steps and the
  `run-mailcap` line shown in the log; CI job time stays under the 8-minute
  timeout.
- [x] Report not verified: a real `noexec` `/tmp` mount (no root here); macOS.
- [x] Ready to commit: `docs/plans/2026-11-26-full-test-fix-backlog.md docs/plans/2026-12-02-test-tooling-followups.md` — `docs: close the test tooling follow-ups`
